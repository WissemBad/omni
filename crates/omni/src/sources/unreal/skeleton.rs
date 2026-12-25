//! Frames and skeletons. Unreal is left-handed, in centimetres, Z up; omni is right-handed, in metres, Z up. Props mirror
//! Y; characters are additionally turned so that they face +Y (what the playermodel builder expects).

use std::f64::consts::FRAC_PI_2;

use omni_formats::unreal::mesh::Bone;

use crate::geom::rint;
use crate::ir::Rig;
use crate::targets::source::humanoid::canonical_names;

pub type M3 = [[f64; 3]; 3];

pub const MIRROR: M3 = [[1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]];
const IDENTITY: M3 = [[1.0, 0.0, 0.0], [0.0, 1.0, 0.0], [0.0, 0.0, 1.0]];

pub fn mul(a: &M3, b: &M3) -> M3 {
    std::array::from_fn(|i| std::array::from_fn(|j| (0..3).map(|k| a[i][k] * b[k][j]).sum()))
}

pub fn apply(m: &M3, v: [f64; 3]) -> [f64; 3] {
    m.map(|r| r[0] * v[0] + r[1] * v[1] + r[2] * v[2])
}

fn transpose(m: &M3) -> M3 {
    std::array::from_fn(|i| std::array::from_fn(|j| m[j][i]))
}

/// Inverse of the transpose; `None` for a flat matrix.
fn cofactors(m: &M3) -> Option<M3> {
    let c: M3 = std::array::from_fn(|i| {
        std::array::from_fn(|j| {
            let (a, b, c, d) = ((i + 1) % 3, (i + 2) % 3, (j + 1) % 3, (j + 2) % 3);
            m[a][c] * m[b][d] - m[a][d] * m[b][c]
        })
    });
    let det: f64 = (0..3).map(|j| m[0][j] * c[0][j]).sum();
    (det.abs() > 1e-30).then(|| c.map(|r| r.map(|x| x / det)))
}

/// The rotation (or reflection) closest to a matrix: bones may be scaled.
fn orthonormal(m: &M3) -> M3 {
    let mut x = *m;
    for _ in 0..60 {
        let Some(y) = cofactors(&x) else {
            return IDENTITY;
        };
        let next: M3 = std::array::from_fn(|i| std::array::from_fn(|j| 0.5 * (x[i][j] + y[i][j])));
        let moved = (0..9)
            .map(|k| (next[k / 3][k % 3] - x[k / 3][k % 3]).abs())
            .fold(0.0, f64::max);
        x = next;
        if moved < 1e-15 {
            break;
        }
    }
    x
}

fn rotation([x, y, z, w]: [f64; 4]) -> M3 {
    let n = x * x + y * y + z * z + w * w;
    if n < 1e-12 {
        return IDENTITY;
    }
    let s = 2.0 / n;
    [
        [1.0 - s * (y * y + z * z), s * (x * y - z * w), s * (x * z + y * w)],
        [s * (x * y + z * w), 1.0 - s * (x * x + z * z), s * (y * z - x * w)],
        [s * (x * z - y * w), s * (y * z + x * w), 1.0 - s * (x * x + y * y)],
    ]
}

/// Rotation (with scale) and position of each bone, in Unreal's frame.
fn world(bones: &[Bone]) -> Vec<(M3, [f64; 3])> {
    let mut out: Vec<(M3, [f64; 3])> = Vec::with_capacity(bones.len());
    for (i, b) in bones.iter().enumerate() {
        let local = rotation(b.rotation).map(|r| std::array::from_fn(|k| r[k] * b.scale[k]));
        let parent = usize::try_from(b.parent).ok().filter(|p| *p < i);
        out.push(match parent.map(|p| out[p]) {
            Some((m, at)) => {
                let t = apply(&m, b.translation);
                (mul(&m, &local), [t[0] + at[0], t[1] + at[1], t[2] + at[2]])
            }
            None => (local, b.translation),
        });
    }
    out
}

/// Matrix from Unreal's frame to omni's for a character: mirrored, then turned about Z to face +Y, from where its left
/// and right limbs are.
pub fn frame(bones: &[Bone]) -> M3 {
    let names: Vec<String> = bones.iter().map(|b| b.name.clone()).collect();
    let canon = canonical_names(&names, &vec![-1; names.len()], None);
    let at = world(bones);
    let mean = |side: &str| {
        let of: Vec<_> = canon
            .iter()
            .zip(&at)
            .filter(|c| c.0.starts_with(side))
            .map(|c| c.1 .1)
            .collect();
        let sum = |k: usize| of.iter().map(|p| apply(&MIRROR, *p)[k] * 0.01).sum::<f64>();
        (!of.is_empty()).then(|| [sum(0) / of.len() as f64, sum(1) / of.len() as f64])
    };
    let (Some(l), Some(r)) = (mean("L_"), mean("R_")) else {
        return MIRROR;
    };
    let left = [l[0] - r[0], l[1] - r[1]];
    if left[0].hypot(left[1]) < 1e-6 {
        return MIRROR;
    }
    // facing = left x up; snapped to quarter turns: rigs are authored facing an axis
    let turn = FRAC_PI_2 - (-left[0]).atan2(left[1]);
    let (s, c) = (rint(turn / FRAC_PI_2) * FRAC_PI_2).sin_cos();
    mul(&[[c, -s, 0.0], [s, c, 0.0], [0.0, 0.0, 1.0]], &MIRROR)
}

/// The bind pose in omni's frame; bones that play a humanoid role take its canonical name.
pub fn rig(bones: &[Bone], frame: &M3) -> Rig {
    let back = transpose(frame);
    let world: Vec<[[f64; 4]; 4]> = world(bones)
        .iter()
        .map(|(m, at)| {
            let r = mul(&mul(frame, &orthonormal(m)), &back);
            let t = apply(frame, *at).map(|x| x * 0.01);
            let row = |i: usize| [r[i][0], r[i][1], r[i][2], t[i]];
            [row(0), row(1), row(2), [0.0, 0.0, 0.0, 1.0]]
        })
        .collect();
    let names: Vec<String> = bones.iter().map(|b| b.name.clone()).collect();
    let parents: Vec<i64> = bones.iter().map(|b| b.parent as i64).collect();
    let across: Vec<f64> = world.iter().map(|m| m[0][3]).collect();
    Rig {
        names: canonical_names(&names, &parents, Some(&across)),
        parents,
        world,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn bone(name: &str, parent: i32, translation: [f64; 3], scale: [f64; 3]) -> Bone {
        Bone {
            name: name.into(),
            parent,
            rotation: [0.0, 0.0, 0.5f64.sqrt(), 0.5f64.sqrt()],
            translation,
            scale,
        }
    }

    #[test]
    fn scaled_bones_keep_a_pure_rotation() {
        let bones = [
            bone("a", -1, [100.0, 0.0, 0.0], [2.0, 3.0, 0.5]),
            bone("b", 0, [10.0, 0.0, 0.0], [1.0; 3]),
        ];
        let r = rig(&bones, &MIRROR);
        for m in &r.world {
            for i in 0..3 {
                let n: f64 = (0..3).map(|j| m[i][j] * m[i][j]).sum();
                assert!((n - 1.0).abs() < 1e-12);
            }
        }
        // a quarter turn then twice 10 cm along the scaled X, mirrored on Y
        let at = [r.world[1][0][3], r.world[1][1][3]];
        assert!((at[0] - 1.0).abs() < 1e-12 && (at[1] + 0.2).abs() < 1e-12);
    }

    #[test]
    fn characters_face_y() {
        // Unreal's mannequin faces +Y with its left on +X
        let limb = |n: &str, x: f64| Bone {
            name: n.into(),
            parent: -1,
            rotation: [0.0, 0.0, 0.0, 1.0],
            translation: [x, 0.0, 100.0],
            scale: [1.0; 3],
        };
        let f = frame(&[limb("hand_l", 50.0), limb("hand_r", -50.0)]);
        let left = apply(&f, [50.0, 0.0, 0.0]);
        assert!((left[0] + 50.0).abs() < 1e-9 && left[1].abs() < 1e-9);
    }
}
