//! Collision pieces of a prop and its solid volume.
//!
//! * The game's own collision shapes when it has some: what the object really collides with.
//! * One convex hull: exact enough for convex-ish props.
//! * Concave props (tables, shelves, chairs): game meshes are built from separate parts (top + legs ...), so one hull
//!   per connected part gives a good concave collision in milliseconds.
//! * A true convex decomposition (see [`super::convex`]) only for concave parts made of one piece, or on request.

use omni_formats::{aloc, geom};

use super::convex;
use super::hull::{self, Hull};
use crate::ir::SubMesh;

/// Metres; larger objects (streets, buildings, terrain) get no collision model: not a prop, and studiomdl chokes on them.
pub const MAX_PROP_SIZE: f64 = 25.0;
/// studiomdl's default limit is 20 convex pieces; Source physics stays cheap below that.
const MAX_HULLS: usize = 16;
/// Decompositions per object (about a second each); further concave parts keep a plain hull.
const CUTS_PER_OBJECT: usize = 2;

type P = [f64; 3];

#[derive(Default)]
pub struct Pieces {
    pub hulls: Vec<Hull>,
    /// m³
    pub solid: f64,
    pub method: &'static str,
}

fn bounds(points: impl IntoIterator<Item = P>) -> (P, P) {
    points
        .into_iter()
        .fold(([f64::INFINITY; 3], [f64::NEG_INFINITY; 3]), |(mut lo, mut hi), p| {
            for a in 0..3 {
                lo[a] = lo[a].min(p[a]);
                hi[a] = hi[a].max(p[a]);
            }
            (lo, hi)
        })
}

fn extent(points: &[P]) -> P {
    if points.is_empty() {
        return [0.0; 3];
    }
    let (lo, hi) = bounds(points.iter().copied());
    [hi[0] - lo[0], hi[1] - lo[1], hi[2] - lo[2]]
}

fn size(points: &[P]) -> f64 {
    extent(points).into_iter().fold(0.0, f64::max)
}

/// Volume of the box around the points: how big a part is.
fn box_volume(points: &[P]) -> f64 {
    extent(points).iter().product()
}

fn center(points: &[P]) -> P {
    let mut c = [0.0; 3];
    for p in points {
        for a in 0..3 {
            c[a] += p[a];
        }
    }
    c.map(|x| x / points.len().max(1) as f64)
}

fn distance(a: P, b: P) -> f64 {
    (0..3).map(|k| (a[k] - b[k]) * (a[k] - b[k])).sum::<f64>().sqrt()
}

/// At most about 4000 points, evenly picked.
fn simplify(points: &[P]) -> Vec<P> {
    const LIMIT: usize = 4000;
    let step = if points.len() <= LIMIT {
        1
    } else {
        points.len() / LIMIT + 1
    };
    points.iter().step_by(step).copied().collect()
}

/// Vertices of each connected part of a mesh (ascending), in the order of their first vertex.
fn components(n: usize, tris: &[[usize; 3]]) -> Vec<Vec<usize>> {
    fn root(parent: &mut [usize], mut i: usize) -> usize {
        while parent[i] != i {
            parent[i] = parent[parent[i]];
            i = parent[i];
        }
        i
    }
    let mut parent: Vec<usize> = (0..n).collect();
    let mut used = vec![false; n];
    for t in tris {
        let a = root(&mut parent, t[0]);
        for v in &t[1..] {
            let b = root(&mut parent, *v);
            parent[b] = a;
        }
        t.iter().for_each(|v| used[*v] = true);
    }
    let mut slot = vec![usize::MAX; n];
    let mut out: Vec<Vec<usize>> = Vec::new();
    for v in (0..n).filter(|v| used[*v]) {
        let r = root(&mut parent, v);
        if slot[r] == usize::MAX {
            slot[r] = out.len();
            out.push(Vec::new());
        }
        out[slot[r]].push(v);
    }
    out
}

/// The biggest groups of points first; those past `max` join the nearest big one.
fn group(clouds: Vec<Vec<P>>, max: usize) -> Vec<Vec<P>> {
    let mut order: Vec<usize> = (0..clouds.len()).collect();
    order.sort_by(|a, b| box_volume(&clouds[*a]).total_cmp(&box_volume(&clouds[*b])));
    order.reverse();
    let (keep, rest) = order.split_at(max.min(order.len()));
    let centers: Vec<P> = keep.iter().map(|i| center(&clouds[*i])).collect();
    let mut groups: Vec<Vec<P>> = keep.iter().map(|i| clouds[*i].clone()).collect();
    for r in rest {
        let c = center(&clouds[*r]);
        let near = (0..centers.len()).min_by(|a, b| distance(centers[*a], c).total_cmp(&distance(centers[*b], c)));
        if let Some(j) = near {
            groups[j].extend(&clouds[*r]);
        }
    }
    groups
}

/// Convex hull per connected part; small parts are attached to the nearest big one.
fn split_parts(verts: &[P], tris: &[[usize; 3]]) -> Vec<Hull> {
    let parts = components(verts.len(), tris);
    if parts.len() < 2 {
        return Vec::new();
    }
    let clouds = parts.iter().map(|c| c.iter().map(|i| verts[*i]).collect()).collect();
    group(clouds, MAX_HULLS)
        .iter()
        .filter_map(|g| hull::hull(&simplify(g)))
        .collect()
}

fn rotate(q: aloc::Q4, p: P) -> P {
    let [x, y, z, w] = q.map(f64::from);
    let m = [
        [
            1.0 - 2.0 * (y * y + z * z),
            2.0 * (x * y - z * w),
            2.0 * (x * z + y * w),
        ],
        [
            2.0 * (x * y + z * w),
            1.0 - 2.0 * (x * x + z * z),
            2.0 * (y * z - x * w),
        ],
        [
            2.0 * (x * z - y * w),
            2.0 * (y * z + x * w),
            1.0 - 2.0 * (x * x + y * y),
        ],
    ];
    m.map(|r| r[0] * p[0] + r[1] * p[1] + r[2] * p[2])
}

fn sphere(radius: f64) -> Vec<P> {
    use std::f64::consts::PI;
    const N: usize = 6;
    (0..2 * N)
        .flat_map(|j| (0..=N).map(move |i| (i, j)))
        .map(|(i, j)| {
            let (th, ph) = (PI * i as f64 / N as f64, PI * j as f64 / N as f64);
            [
                th.sin() * ph.cos() * radius,
                th.sin() * ph.sin() * radius,
                th.cos() * radius,
            ]
        })
        .collect()
}

/// True when many of the points lie well inside their convex hull (works for open meshes too, unlike a volume ratio).
fn concave(points: &[P]) -> bool {
    let Some(d) = hull::depths(points) else {
        return false;
    };
    let limit = (0.05 * size(points)).max(0.02);
    d.iter().filter(|d| **d > limit).count() as f64 > 0.15 * points.len() as f64
}

/// Game collision shape -> point clouds, one per convex piece, in the frame of the mesh (metres).
fn shape_points(s: &aloc::Shape, cuts: &mut usize) -> Vec<Vec<P>> {
    let wide = |v: &aloc::V3| v.map(f64::from);
    let (local, pos, quat): (Vec<P>, &aloc::V3, &aloc::Q4) = match s {
        aloc::Shape::Mesh { verts, tris } => {
            let verts: Vec<P> = verts.iter().map(wide).collect();
            let tris: Vec<[usize; 3]> = tris
                .iter()
                .map(|t| t.map(|i| i as usize))
                .filter(|t| t.iter().all(|i| *i < verts.len()))
                .collect();
            return components(verts.len(), &tris)
                .iter()
                .flat_map(|c| mesh_part(&verts, &tris, c, cuts))
                .collect();
        }
        aloc::Shape::Convex { points, pos, quat, .. } => (points.iter().map(wide).collect(), pos, quat),
        aloc::Shape::Box { half, pos, quat, .. } => {
            let h = wide(half);
            let corner = |c: usize| [4, 2, 1].map(|bit| if c & bit == 0 { -1.0 } else { 1.0 });
            let points = (0..8).map(corner).map(|s| [s[0] * h[0], s[1] * h[1], s[2] * h[2]]);
            (points.collect(), pos, quat)
        }
        aloc::Shape::Sphere { radius, pos, quat, .. } => (sphere(f64::from(*radius)), pos, quat),
        aloc::Shape::Capsule {
            radius,
            half_height,
            pos,
            quat,
            ..
        } => {
            // PhysX capsules lie along their local X axis
            let hh = f64::from(*half_height);
            let ball = sphere(f64::from(*radius));
            let shifted = |x: f64| ball.iter().map(move |p| [p[0] + x, p[1], p[2]]);
            (shifted(hh).chain(shifted(-hh)).collect(), pos, quat)
        }
    };
    let pos = wide(pos);
    let place = |p: P| {
        let r = rotate(*quat, p);
        [r[0] + pos[0], r[1] + pos[1], r[2] + pos[2]]
    };
    vec![local.into_iter().map(place).collect()]
}

/// A connected part of a collision mesh. A clearly concave one (a chair or a table modelled in one piece) is cut into
/// convex pieces: cheap here, collision meshes are low-poly.
fn mesh_part(verts: &[P], tris: &[[usize; 3]], part: &[usize], cuts: &mut usize) -> Vec<Vec<P>> {
    let points: Vec<P> = part.iter().map(|i| verts[*i]).collect();
    let own: Vec<[usize; 3]> = tris
        .iter()
        .filter_map(|t| {
            let at = |v: usize| part.binary_search(&v).ok();
            Some([at(t[0])?, at(t[1])?, at(t[2])?])
        })
        .collect();
    if *cuts > 0 && (12..=4000).contains(&own.len()) && concave(&points) {
        *cuts -= 1;
        let pieces = convex::decompose(&points, &own);
        if !pieces.is_empty() {
            return pieces
                .into_iter()
                .map(|h| h.verts.iter().map(|v| v.map(f64::from)).collect())
                .collect();
        }
    }
    vec![points]
}

/// Largest extent (metres) of a game collision, cheap: to skip scenery before any hull work.
pub fn game_size(coll: &aloc::Collision) -> f64 {
    let wide = |v: &aloc::V3| v.map(f64::from);
    let mut points: Vec<P> = Vec::new();
    for s in &coll.shapes {
        match s {
            aloc::Shape::Mesh { verts, .. } => points.extend(verts.iter().map(wide)),
            aloc::Shape::Convex { points: p, pos, .. } => {
                let o = wide(pos);
                points.extend(p.iter().map(wide).map(|p| [p[0] + o[0], p[1] + o[1], p[2] + o[2]]));
            }
            aloc::Shape::Box { pos, .. } | aloc::Shape::Sphere { pos, .. } | aloc::Shape::Capsule { pos, .. } => {
                points.push(wide(pos))
            }
        }
    }
    size(&points)
}

/// The game's own collision. Convex shapes and primitives map 1:1 to Source convex pieces; triangle meshes give one
/// piece per connected part. Past 16 pieces, the smallest are merged into their nearest neighbour.
pub fn from_game(coll: &aloc::Collision) -> Pieces {
    let mut cuts = CUTS_PER_OBJECT;
    let mut clouds: Vec<Vec<P>> = coll
        .shapes
        .iter()
        .flat_map(|s| shape_points(s, &mut cuts))
        .filter(|c| !c.is_empty())
        .collect();
    if clouds.len() > MAX_HULLS {
        clouds = group(clouds, MAX_HULLS);
    }
    let hulls: Vec<Hull> = clouds.iter().filter_map(|c| hull::hull(&simplify(c))).collect();
    Pieces {
        solid: hulls.iter().map(|h| h.volume).sum(),
        hulls,
        method: "game",
    }
}

#[derive(Clone, Copy, PartialEq, Debug)]
pub enum Method {
    /// The game's own collision, else `Parts`.
    Game,
    Parts,
    Hull,
    /// Convex decomposition.
    Precise,
}

impl Method {
    pub fn parse(s: &str) -> Method {
        match s {
            "parts" => Method::Parts,
            "hull" => Method::Hull,
            // the name of the library omni 1.x used, still in the settings
            "coacd" | "precise" => Method::Precise,
            _ => Method::Game,
        }
    }
}

/// Collision made from the visible mesh.
pub fn from_mesh(subs: &[&SubMesh], method: Method) -> Pieces {
    // merge vertices split at UV/normal seams, so that the topology is that of the real surface
    let mut pos: Vec<f64> = Vec::new();
    let mut idx: Vec<i64> = Vec::new();
    for s in subs {
        let base = (pos.len() / 3) as i64;
        pos.extend(s.positions.iter().flatten().map(|x| f64::from(*x)));
        idx.extend(s.indices.iter().map(|i| i64::from(*i) + base));
    }
    let Ok((verts, tris)) = geom::weld(&pos, &idx, 1e-4) else {
        return Pieces::default();
    };
    let (vol, open) = geom::mesh_volume(&verts, &tris).unwrap_or((0.0, 1.0));
    let verts: Vec<P> = verts.chunks_exact(3).map(|v| [v[0], v[1], v[2]]).collect();
    let tris: Vec<[usize; 3]> = tris
        .chunks_exact(3)
        .map(|t| [t[0] as usize, t[1] as usize, t[2] as usize])
        .collect();
    let Some(single) = hull::hull(&simplify(&verts)) else {
        return Pieces::default();
    };
    let closed = open < 0.02 && vol > 0.0 && vol <= single.volume * 1.05;
    let size = size(&verts);
    if size > MAX_PROP_SIZE {
        return Pieces {
            method: "scenery",
            ..Default::default()
        };
    }
    // the single hull is clearly wrong when the shape fills much less of it (concave or open shapes); objects larger
    // than a few metres are scenery, never thrown around: one hull is enough
    let concave = (!closed || vol < 0.55 * single.volume) && size > 0.25 && size < 6.0;
    if method != Method::Hull && concave {
        let precise = method == Method::Precise;
        let parts = if precise {
            convex::decompose(&verts, &tris)
        } else {
            split_parts(&verts, &tris)
        };
        let total: f64 = parts.iter().map(|p| p.volume).sum();
        // only worth it if the pieces really hug the shape better than the single hull
        if parts.len() > 1 && total < 0.8 * single.volume {
            return Pieces {
                hulls: parts,
                solid: if closed { vol } else { total },
                method: if precise { "precise" } else { "parts" },
            };
        }
    }
    Pieces {
        solid: if closed { vol } else { single.volume * 0.5 },
        hulls: vec![single],
        method: "hull",
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cuboid(lo: [f32; 3], hi: [f32; 3]) -> SubMesh {
        SubMesh {
            positions: (0..8)
                .map(|c| [0, 1, 2].map(|k| if c >> k & 1 == 1 { hi[k] } else { lo[k] }))
                .collect(),
            indices: vec![
                0, 2, 1, 1, 2, 3, 4, 5, 6, 5, 7, 6, 0, 1, 4, 1, 5, 4, 2, 6, 3, 3, 6, 7, 0, 4, 2, 2, 4, 6, 1, 3, 5, 3,
                7, 5,
            ],
            ..Default::default()
        }
    }

    #[test]
    fn parts_of_a_table() {
        let mut subs = vec![cuboid([0., 0., 0.9], [2., 1., 1.])];
        for (x, y) in [(0., 0.), (1.9, 0.), (0., 0.9), (1.9, 0.9)] {
            subs.push(cuboid([x, y, 0.], [x + 0.1, y + 0.1, 0.85]));
        }
        let subs: Vec<&SubMesh> = subs.iter().collect();
        let p = from_mesh(&subs, Method::Parts);
        assert_eq!((p.hulls.len(), p.method), (5, "parts"));
        assert!((p.solid - 0.234).abs() < 1e-4, "{}", p.solid);
        let one = from_mesh(&subs, Method::Hull);
        assert_eq!((one.hulls.len(), one.method), (1, "hull"));
        assert!((one.solid - 0.234).abs() < 1e-4);
        let big = cuboid([0.; 3], [30.; 3]);
        assert_eq!(from_mesh(&[&big], Method::Parts).method, "scenery");
    }

    #[test]
    fn shapes_of_the_game() {
        let q = std::f32::consts::FRAC_1_SQRT_2;
        let c = aloc::Collision {
            shapes: vec![
                aloc::Shape::Box {
                    half: [1., 2., 3.],
                    pos: [0., 0., 0.],
                    quat: [0., 0., q, q], // a quarter turn around Z
                    material: 0,
                },
                aloc::Shape::Capsule {
                    radius: 0.5,
                    half_height: 1.0,
                    pos: [10., 0., 0.],
                    quat: [0., 0., 0., 1.],
                    material: 0,
                },
            ],
            ..Default::default()
        };
        let p = from_game(&c);
        assert_eq!(p.hulls.len(), 2);
        assert!((p.hulls[0].volume - 48.0).abs() < 1e-2);
        let x = p.hulls[0].verts.iter().map(|v| v[0]).fold(0.0, f32::max);
        assert!((x - 2.0).abs() < 1e-4);
        assert!(
            p.hulls[1].volume > 1.6 && p.hulls[1].volume < 2.1,
            "{}",
            p.hulls[1].volume
        );
        assert_eq!(game_size(&c), 10.0);
    }
}
