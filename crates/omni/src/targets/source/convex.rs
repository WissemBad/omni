//! A concave shape cut into a few convex pieces (miniacd), around what the library leaves to its caller: open meshes are
//! first given a closed skin, and the pieces are merged down to a given number.

use miniacd::mesh::Mesh;
use miniacd::{metric, ops, DVec3};
use rayon::prelude::*;

use super::hull::{self, Hull};
use crate::logs;
use crate::memo::{DiskMemo, Pack, Unpack};

/// Concavity accepted in a piece, relative to half the size of the object.
const THRESHOLD: f64 = 0.2;
pub const MAX_PIECES: usize = 8;
/// Voxels per half size of the skin given to an open mesh, and its distance to the mesh in voxels.
const RESOLUTION: f64 = 25.0;
const SKIN: f64 = 0.55;

static MEMO: DiskMemo = DiskMemo::new("hulls", "2-miniacd-0.1.5");

/// Convex pieces of a mesh. Results are kept on disk by mesh content: a piece of work takes about a second, a third of
/// the props have one, and the same shape comes back in every rebuild and in every prop that shares it.
pub fn decompose(verts: &[[f64; 3]], tris: &[[usize; 3]]) -> Vec<Hull> {
    let mut content = Pack::default();
    content.f64s(verts.iter().flatten().copied());
    for i in tris.iter().flatten() {
        content.u32(*i as u32);
    }
    let key = MEMO.key().with(&content.0).finish();
    if let Some(h) = MEMO.get(&key).and_then(|v| unpack(&v)) {
        return h;
    }
    // a shape the library cannot cut keeps its single hull
    let out = logs::guarded("collision", || Ok(run(verts, tris))).unwrap_or_default();
    MEMO.put(&key, pack(&out));
    out
}

fn pack(hulls: &[Hull]) -> Vec<u8> {
    let mut p = Pack::default();
    p.u32(hulls.len() as u32);
    for h in hulls {
        p.f64s([h.volume]).u32(h.verts.len() as u32).u32(h.tris.len() as u32);
        p.f64s(h.verts.iter().flatten().map(|x| f64::from(*x)));
        h.tris.iter().flatten().for_each(|i| {
            p.u32(*i);
        });
    }
    p.0
}

fn unpack(data: &[u8]) -> Option<Vec<Hull>> {
    let mut u = Unpack(data);
    let mut out = Vec::new();
    for _ in 0..u.u32()? {
        let (volume, nv, nt) = (u.f64()?, u.u32()?, u.u32()?);
        let mut h = Hull {
            verts: Vec::new(),
            tris: Vec::new(),
            volume,
        };
        for _ in 0..nv {
            h.verts.push([u.f64()? as f32, u.f64()? as f32, u.f64()? as f32]);
        }
        for _ in 0..nt {
            h.tris.push([u.u32()?, u.u32()?, u.u32()?]);
        }
        out.push(h);
    }
    Some(out)
}

fn run(verts: &[[f64; 3]], tris: &[[usize; 3]]) -> Vec<Hull> {
    let mut mesh = Mesh::new(
        verts.iter().map(|v| DVec3::from_array(*v)).collect(),
        tris.iter().map(|t| t.map(|i| i as u32)).collect(),
    );
    if mesh.is_empty() {
        return Vec::new();
    }
    // the thresholds are relative to the size: work between -1 and 1
    let to_unit = mesh.normalization_transform();
    let back = to_unit.inverse();
    mesh = mesh.transform(&to_unit);
    if !closed(&mesh.faces) {
        mesh = skin(&mesh);
    }
    let config = miniacd::Config {
        threshold: THRESHOLD,
        mcts_iterations: 20,
        mcts_depth: 2,
        mcts_grid_nodes: 8,
        ..Default::default()
    };
    merge(miniacd::run(mesh, &config))
        .into_iter()
        .filter_map(|p| {
            let points: Vec<[f64; 3]> = p.transform(&back).vertices.iter().map(|v| v.to_array()).collect();
            hull::hull(&points)
        })
        .collect()
}

/// Every edge is shared by two triangles that run along it in opposite directions.
fn closed(faces: &[[u32; 3]]) -> bool {
    let mut edges = std::collections::HashSet::new();
    let once = faces
        .iter()
        .all(|f| (0..3).all(|e| edges.insert((f[e], f[(e + 1) % 3]))));
    once && edges.iter().all(|(a, b)| edges.contains(&(*b, *a)))
}

/// Merge the two pieces that lose the least by becoming one, while that loss is acceptable or the pieces too many.
fn merge(mut parts: Vec<Mesh>) -> Vec<Mesh> {
    let cost = |a: &Mesh, b: &Mesh| {
        let mut both = a.clone();
        both.merge(b.clone());
        let hull = ops::convex_hull(&both);
        (metric::concavity_metric(&both, &hull, true), hull)
    };
    let mut table: Vec<(usize, usize, f64, Mesh)> = (0..parts.len())
        .flat_map(|i| (0..i).map(move |j| (j, i)))
        .collect::<Vec<_>>()
        .into_par_iter()
        .map(|(j, i)| {
            let (c, h) = cost(&parts[j], &parts[i]);
            (j, i, c, h)
        })
        .collect();
    let mut alive: Vec<bool> = vec![true; parts.len()];
    while let Some(best) = (0..table.len()).min_by(|a, b| table[*a].2.total_cmp(&table[*b].2)) {
        let count = alive.iter().filter(|a| **a).count();
        if table[best].2 >= THRESHOLD && count <= MAX_PIECES {
            break;
        }
        let (j, i, _, hull) = table.swap_remove(best);
        table.retain(|t| ![t.0, t.1].iter().any(|k| *k == i || *k == j));
        alive[i] = false;
        alive[j] = false;
        parts.push(hull);
        alive.push(true);
        let new = parts.len() - 1;
        let more: Vec<_> = (0..new)
            .filter(|k| alive[*k])
            .collect::<Vec<_>>()
            .into_par_iter()
            .map(|k| {
                let (c, h) = cost(&parts[k], &parts[new]);
                (k, new, c, h)
            })
            .collect();
        table.extend(more);
    }
    parts.into_iter().zip(alive).filter(|p| p.1).map(|p| p.0).collect()
}

// ------------------------------------------------------------------------------------------------ closed skin

struct Grid {
    n: [usize; 3],
    /// Voxel coordinates of the first sample.
    origin: [f64; 3],
    d: Vec<f32>,
}

impl Grid {
    fn at(&self, p: [usize; 3]) -> usize {
        (p[2] * self.n[1] + p[1]) * self.n[0] + p[0]
    }
}

fn distance_to_triangle(p: DVec3, [a, b, c]: [DVec3; 3]) -> f64 {
    let (ab, ac, ap) = (b - a, c - a, p - a);
    let (d1, d2) = (ab.dot(ap), ac.dot(ap));
    if d1 <= 0.0 && d2 <= 0.0 {
        return ap.length();
    }
    let bp = p - b;
    let (d3, d4) = (ab.dot(bp), ac.dot(bp));
    if d3 >= 0.0 && d4 <= d3 {
        return bp.length();
    }
    let vc = d1 * d4 - d3 * d2;
    if vc <= 0.0 && d1 >= 0.0 && d3 <= 0.0 {
        return (ap - ab * (d1 / (d1 - d3))).length();
    }
    let cp = p - c;
    let (d5, d6) = (ab.dot(cp), ac.dot(cp));
    if d6 >= 0.0 && d5 <= d6 {
        return cp.length();
    }
    let vb = d5 * d2 - d1 * d6;
    if vb <= 0.0 && d2 >= 0.0 && d6 <= 0.0 {
        return (ap - ac * (d2 / (d2 - d6))).length();
    }
    let va = d3 * d6 - d5 * d4;
    if va <= 0.0 && d4 - d3 >= 0.0 && d5 - d6 >= 0.0 {
        return (bp - (c - b) * ((d4 - d3) / ((d4 - d3) + (d5 - d6)))).length();
    }
    let k = 1.0 / (va + vb + vc);
    (ap - ab * (vb * k) - ac * (vc * k)).length()
}

/// Distance to the mesh on a grid of voxels, negative inside: a voxel is inside when it is close to the mesh, or cut off
/// from the border of the grid by voxels that are.
fn distances(mesh: &Mesh) -> Grid {
    const BAND: f64 = 2.0;
    let v: Vec<DVec3> = mesh.vertices.iter().map(|p| *p * RESOLUTION).collect();
    let lo = v.iter().fold(DVec3::INFINITY, |m, p| m.min(*p)).floor() - 3.0;
    let hi = v.iter().fold(DVec3::NEG_INFINITY, |m, p| m.max(*p)).ceil() + 3.0;
    let n = (hi - lo).to_array().map(|x| x as usize + 1);
    let mut g = Grid {
        n,
        origin: lo.to_array(),
        d: vec![BAND as f32; n[0] * n[1] * n[2]],
    };
    for f in &mesh.faces {
        let t = f.map(|i| v[i as usize]);
        let a = (t[0].min(t[1]).min(t[2]) - BAND - lo).ceil().to_array();
        let b = (t[0].max(t[1]).max(t[2]) + BAND - lo).floor().to_array();
        let r = |k: usize| a[k].max(0.0) as usize..=(b[k] as usize).min(n[k] - 1);
        for z in r(2) {
            for y in r(1) {
                for x in r(0) {
                    let i = g.at([x, y, z]);
                    let d = distance_to_triangle(lo + DVec3::new(x as f64, y as f64, z as f64), t) as f32;
                    g.d[i] = g.d[i].min(d);
                }
            }
        }
    }
    let skin = SKIN as f32;
    let mut out = vec![false; g.d.len()];
    let mut todo = vec![[0usize; 3]];
    out[0] = true;
    while let Some(p) = todo.pop() {
        for k in 0..3 {
            for up in [false, true] {
                let mut q = p;
                if (up && p[k] + 1 == n[k]) || (!up && p[k] == 0) {
                    continue;
                }
                q[k] = if up { p[k] + 1 } else { p[k] - 1 };
                let i = g.at(q);
                if !out[i] && g.d[i] > skin {
                    out[i] = true;
                    todo.push(q);
                }
            }
        }
    }
    for (d, out) in g.d.iter_mut().zip(&out) {
        *d = if *out {
            *d - skin
        } else {
            (*d - skin).min(-1e-4).max(-(*d).max(skin))
        };
    }
    g
}

/// A closed surface around the mesh, half a voxel away: one vertex per voxel cell the surface goes through, one quad per
/// grid edge it crosses.
fn skin(mesh: &Mesh) -> Mesh {
    let g = distances(mesh);
    let [nx, ny, nz] = g.n;
    let mut cell = vec![u32::MAX; g.d.len()];
    let mut out = Mesh::empty();
    let corner = |c: usize| [c & 1, c >> 1 & 1, c >> 2 & 1];
    for z in 0..nz - 1 {
        for y in 0..ny - 1 {
            for x in 0..nx - 1 {
                let d: [f32; 8] = std::array::from_fn(|c| {
                    let k = corner(c);
                    g.d[g.at([x + k[0], y + k[1], z + k[2]])]
                });
                let inside = d.iter().filter(|v| **v < 0.0).count();
                if inside == 0 || inside == 8 {
                    continue;
                }
                let (mut sum, mut count) = (DVec3::ZERO, 0.0);
                for a in 0..8 {
                    for k in 0..3 {
                        let b = a | 1 << k;
                        if b == a || (d[a] < 0.0) == (d[b] < 0.0) {
                            continue;
                        }
                        let mut p = corner(a).map(|v| v as f64);
                        p[k] = f64::from(d[a] / (d[a] - d[b]));
                        sum += DVec3::from_array(p);
                        count += 1.0;
                    }
                }
                let at = DVec3::new(x as f64, y as f64, z as f64) + sum / count + DVec3::from_array(g.origin);
                cell[g.at([x, y, z])] = out.vertices.len() as u32;
                out.vertices.push(at / RESOLUTION);
            }
        }
    }
    for z in 1..nz - 1 {
        for y in 1..ny - 1 {
            for x in 1..nx - 1 {
                let p = [x, y, z];
                let here = g.d[g.at(p)] < 0.0;
                for k in 0..3 {
                    let mut q = p;
                    q[k] += 1;
                    if here == (g.d[g.at(q)] < 0.0) {
                        continue;
                    }
                    let (u, v) = ((k + 1) % 3, (k + 2) % 3);
                    let c = |du: usize, dv: usize| {
                        let mut r = p;
                        r[u] -= du;
                        r[v] -= dv;
                        cell[g.at(r)]
                    };
                    let [a, b, c, d] = [c(0, 0), c(1, 0), c(1, 1), c(0, 1)];
                    let quad = if here {
                        [[a, b, c], [a, c, d]]
                    } else {
                        [[a, c, b], [a, d, c]]
                    };
                    out.faces.extend(quad);
                }
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    pub fn cuboid(lo: [f64; 3], hi: [f64; 3], open: bool) -> (Vec<[f64; 3]>, Vec<[usize; 3]>) {
        let v = (0..8)
            .map(|c| [0, 1, 2].map(|k| if c >> k & 1 == 1 { hi[k] } else { lo[k] }))
            .collect();
        let mut t = vec![
            [0, 2, 1],
            [1, 2, 3],
            [4, 5, 6],
            [5, 7, 6],
            [0, 1, 4],
            [1, 5, 4],
            [2, 6, 3],
            [3, 6, 7],
            [0, 4, 2],
            [2, 4, 6],
            [1, 3, 5],
            [3, 7, 5],
        ];
        if open {
            t.truncate(10);
        }
        (v, t)
    }

    /// A table: a top and four legs, in one mesh.
    fn table(open: bool) -> (Vec<[f64; 3]>, Vec<[usize; 3]>) {
        let mut out = cuboid([0., 0., 0.9], [2., 1., 1.], open);
        for (x, y) in [(0., 0.), (1.9, 0.), (0., 0.9), (1.9, 0.9)] {
            let (v, t) = cuboid([x, y, 0.], [x + 0.1, y + 0.1, 0.9], open);
            let n = out.0.len();
            out.0.extend(v);
            out.1.extend(t.iter().map(|t| t.map(|i| i + n)));
        }
        out
    }

    #[test]
    fn an_open_box_gets_a_closed_skin() {
        let (v, t) = cuboid([-1.; 3], [1.; 3], true);
        let m = Mesh::new(
            v.into_iter().map(DVec3::from_array).collect(),
            t.iter().map(|t| t.map(|i| i as u32)).collect(),
        );
        assert!(!closed(&m.faces));
        let s = skin(&m);
        let mut edges = std::collections::HashMap::new();
        for f in &s.faces {
            for e in 0..3 {
                *edges.entry((f[e], f[(e + 1) % 3])).or_insert(0) += 1;
            }
        }
        assert!(edges.iter().all(|((a, b), n)| edges.get(&(*b, *a)) == Some(n)));
        // the walls of a box whose side is missing: a thin shell, not a full block
        let vol = ops::volume(&s);
        assert!(vol > 0.5 && vol < 4.0, "{vol}");
    }

    #[test]
    fn a_table_is_not_a_block() {
        for open in [false, true] {
            let (v, t) = table(open);
            let parts = run(&v, &t);
            let volume: f64 = parts.iter().map(|p| p.volume).sum();
            assert!(parts.len() > 1 && parts.len() <= MAX_PIECES, "{}", parts.len());
            assert!(volume < 1.2, "{volume}");
            let back = unpack(&pack(&parts)).unwrap();
            assert_eq!(back, parts);
        }
    }
}
