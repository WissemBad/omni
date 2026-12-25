use crate::{
    mesh::Mesh,
    ops::{self, Aabb, CanonicalPlane},
};

/// Mesh and accompanying data for a single part.
#[derive(Clone)]
pub struct Part {
    /// The bounding box of the part.
    pub bounds: Aabb,
    /// The volume of the convex hull which is not in the mesh.
    pub excess: f64,
    /// The part mesh data.
    pub mesh: Mesh,
}

impl Part {
    pub fn from_mesh(mesh: Mesh) -> Part {
        let hull = ops::convex_hull(&mesh);

        Part {
            bounds: ops::bbox(&mesh),
            excess: (ops::volume(&hull) - ops::volume(&mesh)).max(0.0),
            mesh,
        }
    }

    /// One part per connected piece of the mesh.
    pub fn components(mesh: Mesh) -> Vec<Part> {
        mesh.components().into_iter().map(Part::from_mesh).collect()
    }

    /// Slice this part at the given relative canonical plane. Each side gives
    /// one part per connected piece.
    pub fn slice(&self, plane: CanonicalPlane) -> Vec<Part> {
        let lb = self.bounds.min[plane.axis];
        let ub = self.bounds.max[plane.axis];
        let abs_plane = plane.denormalize(lb, ub);

        let (lhs, rhs) = ops::slice(&self.mesh, &abs_plane);

        let mut parts = Part::components(lhs);
        parts.extend(Part::components(rhs));
        parts
    }
}

/// An action which can be taken by the MCTS. References a part index in the
/// state part vector to be sliced at the given normalized slicing plane.
#[derive(Copy, Clone)]
pub struct Action {
    pub plane: CanonicalPlane,
}

impl Action {
    pub fn new(plane: CanonicalPlane) -> Self {
        Self { plane }
    }

    pub fn valid_actions_for_axis(axis: usize, num_nodes: usize) -> impl Iterator<Item = Self> {
        (0..num_nodes).map(move |i| {
            // Splits should not occur right at the edge of the mesh
            // (e.g. normalized bias=0.0 or bias=1.0) as they would
            // be one-sided.
            let ratio = (i + 1) as f64 / (num_nodes + 1) as f64;
            Action::new(CanonicalPlane { axis, bias: ratio })
        })
    }

    /// Computes all of the various slicing planes which can be used by the tree
    /// search. The worst part in the parts list is always operated on.
    ///
    /// The number of slicing planes is dictated by the `num_nodes` parameter.
    ///
    /// Returns a shuffled vector of actions.
    pub fn valid_actions(num_nodes: usize) -> impl Iterator<Item = Self> {
        (0..3).flat_map(move |axis| Action::valid_actions_for_axis(axis, num_nodes))
    }
}

/// The state at a particular node in the tree.
#[derive(Clone)]
pub struct State {
    /// Parts sorted by excess volume in ascending order (worst is last).
    pub parts: Vec<Part>,
    pub depth: usize,
}

impl State {
    /// Returns the index of the part with the largest excess volume.
    fn worst_part_index(&self) -> usize {
        // Parts are kept in order such that the last element is the worst.
        self.parts.len() - 1
    }

    /// Apply the given slicing plane to the current state, returning a new
    /// state with one part replaced by its slices. The worst part (by excess volume) is
    /// always chosen as the action target.
    pub fn step(&self, action: Action) -> Self {
        if self.parts.is_empty() {
            return Self {
                parts: Vec::new(),
                depth: self.depth + 1,
            };
        }
        let part_idx = self.worst_part_index();
        let part = &self.parts[part_idx];

        // Convert the slice ratio to an absolute bias.
        let slices = part.slice(action.plane);

        Self {
            parts: {
                let mut parts = self.parts.clone();
                parts.remove(part_idx);

                let mut insert_sorted = |part: Part| {
                    let pos = parts
                        .binary_search_by(|probe| probe.excess.total_cmp(&part.excess))
                        .unwrap_or_else(|e| e);
                    parts.insert(pos, part);
                };

                slices.into_iter().for_each(&mut insert_sorted);

                parts
            },
            depth: self.depth + 1,
        }
    }

    /// The cost is the volume that the convex hulls of the parts add to the
    /// object. Unlike the concavity of the worst part, any useful cut lowers it,
    /// even when that part needs several cuts to become convex.
    pub fn cost(&self) -> f64 {
        self.parts.iter().map(|p| p.excess).sum()
    }
}
