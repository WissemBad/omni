//! Geometry clean-up shared by every target.

use std::collections::HashSet;

use crate::ir::SubMesh;

/// Rounds half to even, as every cached grid of omni does.
pub fn rint(x: f64) -> f64 {
    x.round_ties_even()
}

/// Row-major 4x4 matrix, column vectors (`p' = M p`).
pub type M4 = [[f64; 4]; 4];

pub const IDENTITY: M4 = [[1., 0., 0., 0.], [0., 1., 0., 0.], [0., 0., 1., 0.], [0., 0., 0., 1.]];

pub fn mul4(a: &M4, b: &M4) -> M4 {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..4).map(|k| a[i][k] * b[k][j]).sum()))
}

/// Inverse (Gauss-Jordan with pivots); the identity for a matrix that has none.
pub fn inverse(m: &M4) -> M4 {
    let (mut a, mut out) = (*m, IDENTITY);
    for c in 0..4 {
        let p = (c..4)
            .max_by(|i, j| a[*i][c].abs().total_cmp(&a[*j][c].abs()))
            .unwrap_or(c);
        if a[p][c].abs() < 1e-300 {
            return IDENTITY;
        }
        a.swap(c, p);
        out.swap(c, p);
        let d = a[c][c];
        for k in 0..4 {
            a[c][k] /= d;
            out[c][k] /= d;
        }
        for r in (0..4).filter(|r| *r != c) {
            let f = a[r][c];
            for k in 0..4 {
                a[r][k] -= f * a[c][k];
                out[r][k] -= f * out[c][k];
            }
        }
    }
    out
}

/// Position carried by a bone matrix.
pub fn origin(m: &M4) -> [f64; 3] {
    [m[0][3], m[1][3], m[2][3]]
}

/// A point through a matrix.
pub fn apply(m: &M4, p: [f64; 3]) -> [f64; 3] {
    std::array::from_fn(|i| m[i][0] * p[0] + m[i][1] * p[1] + m[i][2] * p[2] + m[i][3])
}

pub fn sub(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [a[0] - b[0], a[1] - b[1], a[2] - b[2]]
}

pub fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

/// Remove triangles that sit exactly on a triangle of an earlier submesh with the same facing.
///
/// Two coplanar layers fight for the depth buffer and flicker; back-to-back (opposite facing) pairs are legitimate
/// double-sided surfaces and are kept. Returns the number of triangles removed. A triangle is identified by its
/// centroid on a 2 mm grid and its normal rounded to a third; each triangle is compared with those *kept* in earlier
/// submeshes (twins inside one submesh are left alone).
pub fn dedupe_overlapping(submeshes: &mut [SubMesh]) -> usize {
    let mut kept: HashSet<[i64; 6]> = HashSet::new();
    let mut removed = 0;
    for sm in submeshes {
        if sm.indices.len() < 3 {
            continue;
        }
        let mut fresh = Vec::new();
        let mut out = Vec::with_capacity(sm.indices.len());
        for t in sm.indices.chunks_exact(3) {
            let p = [0, 1, 2].map(|k| sm.positions[t[k] as usize]);
            let n = cross(sub(p[1], p[0]), sub(p[2], p[0]));
            let mut ln = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
            if ln == 0.0 {
                ln = 1.0;
            }
            let mut key = [0i64; 6];
            for a in 0..3 {
                // single precision throughout, like the vertices
                let c = (p[0][a] + p[1][a] + p[2][a]) / 3.0;
                key[a] = (c / 0.002f32).round_ties_even() as i64;
                key[a + 3] = (n[a] / ln * 3.0).round_ties_even() as i64;
            }
            if kept.contains(&key) {
                removed += 1;
            } else {
                fresh.push(key);
                out.extend_from_slice(t);
            }
        }
        kept.extend(fresh);
        sm.indices = out;
    }
    removed
}

#[cfg(test)]
mod tests {
    use super::*;

    fn quad(flip: bool) -> SubMesh {
        SubMesh {
            positions: vec![[0., 0., 0.], [1., 0., 0.], [1., 1., 0.], [0., 1., 0.]],
            indices: if flip {
                vec![2, 1, 0, 3, 2, 0]
            } else {
                vec![0, 1, 2, 0, 2, 3]
            },
            ..Default::default()
        }
    }

    #[test]
    fn overlapping_layers_lose_their_twins() {
        let mut s = vec![quad(false), quad(false), quad(true)];
        assert_eq!(dedupe_overlapping(&mut s), 2);
        assert_eq!(s.iter().map(|x| x.indices.len()).collect::<Vec<_>>(), [6, 0, 6]);
    }
}
