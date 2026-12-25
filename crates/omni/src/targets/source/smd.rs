//! SMD (Studiomdl Data) writers: static reference mesh and physics hulls.

use std::fmt::Write;
use std::path::Path;

use anyhow::{Error, Result};
use indexmap::IndexMap;
use omni_formats::smd;

use super::hull::Hull;
use crate::files;
use crate::ir::SubMesh;

const HEADER: &str = "version 1\nnodes\n0 \"root\" -1\nend\nskeleton\ntime 0\n0 0 0 0 0 0 0\nend\ntriangles\n";

/// Triangles in the file's own winding (verified in game: reversing them shows inside-out models). `names`: material
/// key -> material file. Returns the number of triangles.
pub fn write_reference(path: &Path, subs: &[&SubMesh], names: &IndexMap<String, String>, scale: f32) -> Result<usize> {
    let mut out = String::from(HEADER);
    let mut count = 0;
    for s in subs {
        let pos: Vec<f64> = s.positions.iter().flatten().map(|x| f64::from(x * scale)).collect();
        let nrm: Vec<f64> = s.normals.iter().flatten().map(|x| f64::from(*x)).collect();
        let uv: Vec<f64> = s
            .uvs
            .iter()
            .flat_map(|u| [f64::from(u[0]), 1.0 - f64::from(u[1])])
            .collect();
        let idx: Vec<i64> = s.indices.iter().map(|i| i64::from(*i)).collect();
        let name = names.get(&s.material_key).map_or("default", String::as_str);
        let (text, n) = smd::static_triangles(name, &pos, &nrm, &uv, &idx).map_err(Error::msg)?;
        out += &text;
        count += n;
    }
    out += "end\n";
    files::write(path, out)?;
    Ok(count)
}

/// Every hull becomes one convex piece.
pub fn write_hulls(path: &Path, hulls: &[Hull], scale: f32) -> Result<()> {
    let mut out = String::from(HEADER);
    for h in hulls {
        for t in &h.tris {
            out += "phys\n";
            for i in t {
                let [x, y, z] = h.verts[*i as usize].map(|x| x * scale);
                let _ = writeln!(out, "0 {x:.5} {y:.5} {z:.5} 0 0 1 0 0");
            }
        }
    }
    out += "end\n";
    files::write(path, out)?;
    Ok(())
}
