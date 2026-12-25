//! Convex hulls computed exactly: points are snapped to a grid (10 µm by default) and every test is an integer one, so
//! flat, thin or duplicated points can neither fail nor give an inside-out piece.

type V = [i64; 3];

/// Vertices, triangles seen counter-clockwise from outside, volume (m³).
#[derive(Clone, Debug, PartialEq)]
pub struct Hull {
    pub verts: Vec<[f32; 3]>,
    pub tris: Vec<[u32; 3]>,
    pub volume: f64,
}

const GRID: f64 = 1e5;

struct Face {
    v: [usize; 3],
    /// Neighbour across the edge v[i] -> v[i+1].
    next: [usize; 3],
    n: [i128; 3],
    outside: Vec<usize>,
    alive: bool,
}

fn sub(a: V, b: V) -> [i128; 3] {
    [0, 1, 2].map(|i| i128::from(a[i]) - i128::from(b[i]))
}

fn cross(a: [i128; 3], b: [i128; 3]) -> [i128; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

fn dot(a: [i128; 3], b: [i128; 3]) -> i128 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

struct Quick<'a> {
    p: &'a [V],
    faces: Vec<Face>,
}

impl Quick<'_> {
    fn face(&mut self, v: [usize; 3]) -> usize {
        let [a, b, c] = v.map(|i| self.p[i]);
        self.faces.push(Face {
            v,
            next: [usize::MAX; 3],
            n: cross(sub(b, a), sub(c, a)),
            outside: Vec::new(),
            alive: true,
        });
        self.faces.len() - 1
    }

    /// More than 0: `i` is strictly outside the plane of the face.
    fn side(&self, f: usize, i: usize) -> i128 {
        let f = &self.faces[f];
        dot(f.n, sub(self.p[i], self.p[f.v[0]]))
    }

    fn assign(&mut self, points: Vec<usize>, faces: &[usize]) {
        for i in points {
            if let Some(f) = faces.iter().find(|f| self.side(**f, i) > 0) {
                self.faces[*f].outside.push(i);
            }
        }
    }

    /// Add the farthest point of `f`: the faces that see it are replaced by a fan around it.
    fn expand(&mut self, f: usize) -> Option<Vec<usize>> {
        let tip = *self.faces[f].outside.iter().max_by_key(|i| self.side(f, **i))?;
        let mut seen = vec![f];
        self.faces[f].alive = false;
        let mut horizon: Vec<(usize, usize, usize)> = Vec::new(); // edge a -> b, face beyond it
        let mut k = 0;
        while k < seen.len() {
            let (v, next) = (self.faces[seen[k]].v, self.faces[seen[k]].next);
            for e in 0..3 {
                let g = next[e];
                if !self.faces[g].alive {
                    continue;
                }
                if self.side(g, tip) > 0 {
                    self.faces[g].alive = false;
                    seen.push(g);
                } else {
                    horizon.push((v[e], v[(e + 1) % 3], g));
                }
            }
            k += 1;
        }
        // an edge between two faces that both turned out to be visible is not part of the horizon
        horizon.retain(|h| self.faces[h.2].alive);
        let first = self.faces.len();
        for &(a, b, g) in &horizon {
            let n = self.face([a, b, tip]);
            self.faces[n].next[0] = g;
            let back = (0..3).find(|e| self.faces[g].v[*e] == b && self.faces[g].v[(e + 1) % 3] == a)?;
            self.faces[g].next[back] = n;
        }
        let new: Vec<usize> = (first..self.faces.len()).collect();
        for &n in &new {
            let [a, b, _] = self.faces[n].v;
            let after = new.iter().copied().find(|m| self.faces[*m].v[0] == b)?;
            let before = new.iter().copied().find(|m| self.faces[*m].v[1] == a)?;
            self.faces[n].next[1] = after;
            self.faces[n].next[2] = before;
        }
        for s in seen {
            let points = std::mem::take(&mut self.faces[s].outside);
            self.assign(points, &new);
        }
        Some(new)
    }
}

/// Triangles of the hull of distinct points, `None` when they are all in one plane.
fn quickhull(p: &[V]) -> Option<Vec<[usize; 3]>> {
    if p.len() < 4 {
        return None;
    }
    let size = |v: [i128; 3]| v.iter().map(|x| (*x as f64) * (*x as f64)).sum::<f64>();
    let far = |f: &dyn Fn(usize) -> f64| (0..p.len()).max_by(|a, b| f(*a).total_cmp(&f(*b)));
    let a = far(&|i| -(p[i][0] as f64))?;
    let b = far(&|i| size(sub(p[i], p[a])))?;
    let ab = sub(p[b], p[a]);
    let c = far(&|i| size(cross(ab, sub(p[i], p[a]))))?;
    let n = cross(ab, sub(p[c], p[a]));
    let d = (0..p.len()).max_by_key(|i| dot(n, sub(p[*i], p[a])).abs())?;
    let side = dot(n, sub(p[d], p[a]));
    if side == 0 {
        return None;
    }
    let (b, c) = if side > 0 { (c, b) } else { (b, c) };
    let mut q = Quick { p, faces: Vec::new() };
    for v in [[a, b, c], [a, d, b], [b, d, c], [c, d, a]] {
        q.face(v);
    }
    // neighbours of the first tetrahedron
    for f in 0..4 {
        for e in 0..3 {
            let (x, y) = (q.faces[f].v[e], q.faces[f].v[(e + 1) % 3]);
            q.faces[f].next[e] =
                (0..4).find(|g| (0..3).any(|k| q.faces[*g].v[k] == y && q.faces[*g].v[(k + 1) % 3] == x))?;
        }
    }
    q.assign((0..p.len()).collect(), &[0, 1, 2, 3]);
    let mut todo = vec![0, 1, 2, 3];
    while let Some(f) = todo.pop() {
        if q.faces[f].alive && !q.faces[f].outside.is_empty() {
            todo.extend(q.expand(f)?);
        }
    }
    // only the corners: a point in the middle of an edge or of a flat face says nothing
    let mut at: Vec<Vec<usize>> = vec![Vec::new(); p.len()];
    for (i, f) in q.faces.iter().enumerate().filter(|f| f.1.alive) {
        f.v.iter().for_each(|v| at[*v].push(i));
    }
    let same = |f: usize, g: usize| q.faces[g].v.iter().all(|v| q.side(f, *v) == 0);
    let corner = |around: &[usize]| {
        let mut planes: Vec<usize> = Vec::new();
        for &f in around {
            if !planes.iter().any(|g| same(*g, f)) {
                planes.push(f);
            }
        }
        planes.len() >= 3
    };
    let used = at.iter().filter(|a| !a.is_empty()).count();
    let corners: Vec<usize> = (0..p.len()).filter(|i| corner(&at[*i])).collect();
    if corners.len() < used {
        let kept: Vec<V> = corners.iter().map(|i| p[*i]).collect();
        return Some(quickhull(&kept)?.into_iter().map(|t| t.map(|i| corners[i])).collect());
    }
    Some(q.faces.iter().filter(|f| f.alive).map(|f| f.v).collect())
}

fn snap(points: &[[f64; 3]], grid: f64) -> Vec<V> {
    let mut p: Vec<V> = points
        .iter()
        .map(|v| v.map(|x| (x * grid).round_ties_even() as i64))
        .collect();
    p.sort_unstable();
    p.dedup();
    p
}

/// Hull of a cloud of points (metres). Flat, thin or tiny geometry is replaced by its box, at least 4 mm thick.
pub fn hull(points: &[[f64; 3]]) -> Option<Hull> {
    let mut p = snap(points, GRID);
    let first = *p.first()?;
    let (mut lo, mut hi) = (first, first);
    for v in &p {
        for a in 0..3 {
            lo[a] = lo[a].min(v[a]);
            hi[a] = hi[a].max(v[a]);
        }
    }
    let thin = (0.004 * GRID) as i64;
    if p.len() < 4 || (0..3).any(|a| hi[a] - lo[a] < thin) {
        for a in 0..3 {
            hi[a] = hi[a].max(lo[a] + thin);
        }
        p = [lo[0], hi[0]]
            .iter()
            .flat_map(|x| [lo[1], hi[1]].map(|y| (*x, y)))
            .flat_map(|(x, y)| [lo[2], hi[2]].map(|z| [x, y, z]))
            .collect();
    }
    let tris = quickhull(&p)?;
    let mut ids: Vec<usize> = tris.iter().flatten().copied().collect();
    ids.sort_unstable();
    ids.dedup();
    let at = |i: usize| p[i].map(|x| x as f64 / GRID);
    let origin = at(ids[0]);
    let volume: f64 = tris
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| {
                let v = at(i);
                [v[0] - origin[0], v[1] - origin[1], v[2] - origin[2]]
            });
            a[0] * (b[1] * c[2] - b[2] * c[1]) + a[1] * (b[2] * c[0] - b[0] * c[2]) + a[2] * (b[0] * c[1] - b[1] * c[0])
        })
        .sum();
    Some(Hull {
        verts: ids.iter().map(|i| at(*i).map(|x| x as f32)).collect(),
        tris: tris
            .iter()
            .map(|t| t.map(|i| ids.binary_search(&i).unwrap_or(0) as u32))
            .collect(),
        volume: volume / 6.0,
    })
}

/// Distance from each point to the closest plane of the hull of the cloud, `None` when it is flat.
pub fn depths(points: &[[f64; 3]]) -> Option<Vec<f64>> {
    let p = snap(points, GRID);
    let planes: Vec<([f64; 3], f64)> = quickhull(&p)?
        .iter()
        .map(|t| {
            let [a, b, c] = t.map(|i| p[i]);
            let n = cross(sub(b, a), sub(c, a)).map(|x| x as f64);
            let l = n.iter().map(|x| x * x).sum::<f64>().sqrt();
            let n = n.map(|x| x / l);
            let a = a.map(|x| x as f64 / GRID);
            (n, n[0] * a[0] + n[1] * a[1] + n[2] * a[2])
        })
        .collect();
    let depth = |v: &[f64; 3]| {
        planes
            .iter()
            .map(|(n, d)| d - (n[0] * v[0] + n[1] * v[1] + n[2] * v[2]))
            .fold(f64::INFINITY, f64::min)
    };
    Some(points.iter().map(depth).collect())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn random(n: usize) -> Vec<[f64; 3]> {
        let mut s = 12345u64;
        let mut r = move || {
            s = s.wrapping_mul(6364136223846793005).wrapping_add(1442695040888963407);
            (s >> 40) as f64 / (1u64 << 24) as f64
        };
        (0..n).map(|_| [r(), r(), r()]).collect()
    }

    fn check(points: &[[f64; 3]], h: &Hull) {
        // closed, and every point inside
        let mut edges = std::collections::HashSet::new();
        for t in &h.tris {
            for e in 0..3 {
                assert!(edges.insert((t[e], t[(e + 1) % 3])));
            }
        }
        assert!(edges.iter().all(|(a, b)| edges.contains(&(*b, *a))));
        assert_eq!(h.verts.len() + h.tris.len(), edges.len() / 2 + 2);
        assert!(depths(points).unwrap().iter().all(|d| *d > -2e-5));
    }

    #[test]
    fn a_cube_keeps_its_eight_corners() {
        // corners, edge middles, face middles and the centre
        let pts: Vec<[f64; 3]> = (0..27)
            .map(|i| [i % 3, i / 3 % 3, i / 9].map(|x| f64::from(x) * 0.5))
            .collect();
        let h = hull(&pts).unwrap();
        assert_eq!((h.verts.len(), h.tris.len()), (8, 12));
        assert!((h.volume - 1.0).abs() < 1e-9);
        check(&pts, &h);
    }

    #[test]
    fn round_and_random_clouds() {
        let sphere: Vec<[f64; 3]> = random(4000)
            .into_iter()
            .map(|v| {
                let v = v.map(|x| x - 0.5);
                let l = (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt().max(1e-9);
                v.map(|x| x / l)
            })
            .collect();
        for pts in [random(500), sphere] {
            let h = hull(&pts).unwrap();
            check(&pts, &h);
        }
    }

    #[test]
    fn flat_points_give_a_thin_box() {
        let h = hull(&[[0., 0., 1.], [1., 0., 1.], [0., 1., 1.]]).unwrap();
        assert_eq!(h.verts.len(), 8);
        assert!((h.volume - 0.004).abs() < 1e-9);
        assert_eq!(hull(&[]), None);
        assert_eq!(depths(&[[0., 0., 0.], [1., 0., 0.], [0., 1., 0.], [1., 1., 0.]]), None);
        // a tilted plane
        let h = hull(&[[0., 0., 0.], [1., 0., 1.], [0., 1., 1.], [1., 1., 2.]]);
        assert!(h.is_none());
    }
}
