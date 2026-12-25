//! BORG (bone rig) decoder, 007 First Light: bone names, hierarchy and bind pose.

use anyhow::{bail, Result};

use super::bytes::*;
use crate::geom::mul4 as mul;
use crate::ir::Rig;

/// Rotation matrix of the quaternion x y z w.
fn rotation(q: [f64; 4]) -> [[f64; 3]; 3] {
    let [x, y, z, w] = q;
    let n = x * x + y * y + z * z + w * w;
    if n < 1e-12 {
        return [[1., 0., 0.], [0., 1., 0.], [0., 0., 1.]];
    }
    let s = 2.0 / n;
    [
        [1.0 - s * (y * y + z * z), s * (x * y - z * w), s * (x * z + y * w)],
        [s * (x * y + z * w), 1.0 - s * (x * x + z * z), s * (y * z - x * w)],
        [s * (x * z - y * w), s * (y * z + x * w), 1.0 - s * (x * x + y * y)],
    ]
}

/// Local poses are stored directly in the mesh frame (Z up, metres) with inverse (conjugated) rotations; verified: with
/// these, thighs/shins/arms are vertical/diagonal as in the mesh and bone origins land inside the matching body parts.
pub fn parse(d: &[u8]) -> Result<Rig> {
    let hdr = u64_at(d, 0)? as usize;
    let n = u32_at(d, hdr)? as usize;
    let (defs, bind) = (
        u32_at(d, hdr.saturating_add(8))? as usize,
        u32_at(d, hdr + 12)? as usize,
    );
    let mut rig = Rig::default();
    for (i, (def, pose)) in records(d, defs, n, 64)?.zip(records(d, bind, n, 32)?).enumerate() {
        let parent = i32_at(def, 12)? as i64;
        let name = &def[28..62];
        let end = name.iter().position(|b| *b == 0).unwrap_or(name.len());
        rig.names.push(String::from_utf8_lossy(&name[..end]).into_owned());
        rig.parents.push(parent);
        let v = f32s::<8>(pose, 0)?.map(f64::from);
        let r = rotation([-v[0], -v[1], -v[2], v[3]]);
        let mut m = [[0.0; 4]; 4];
        for k in 0..3 {
            m[k][..3].copy_from_slice(&r[k]);
            m[k][3] = v[4 + k];
        }
        m[3][3] = 1.0;
        if parent >= i as i64 {
            bail!("bone {i} comes before its parent");
        }
        rig.world.push(match usize::try_from(parent) {
            Ok(p) => mul(&rig.world[p], &m),
            Err(_) => m,
        });
    }
    Ok(rig)
}
