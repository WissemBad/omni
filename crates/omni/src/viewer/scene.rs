//! What the 3D view loads: a compiled model as a GLB, and its texture layout as a picture.

use std::path::{Path, PathBuf};

use anyhow::{Context, Result};

use super::compiled::{compact, read_geometry, read_mdl, Geometry, Model};
use super::describe::{material, Textures};
use super::{asset_base, find_vtx};
use crate::files;
use crate::geom::M4;
use crate::ir::Rig;
use crate::preview::{self, Look, Node};
use crate::targets::source::build::UNITS_PER_METER;
use crate::targets::source::character::read_vtf;

/// The model `rel` of `root` and the vertices of one level of detail.
pub fn load(root: &Path, rel: &str, lod: usize) -> Result<(Model, Geometry)> {
    let file = root.join(rel);
    let model = read_mdl(&std::fs::read(&file)?)?;
    let stem = file.with_extension("");
    let vtx = find_vtx(&stem).context("Fichiers vvd/vtx manquants")?;
    let vvd = std::fs::read(files::with_suffix(&stem, ".vvd")).context("Fichiers vvd/vtx manquants")?;
    let g = read_geometry(&model, &vvd, &std::fs::read(vtx)?, lod)?;
    Ok((model, g))
}

/// The skeleton (metres) of a model whose vertices follow more than one bone.
fn skeleton(model: &Model, g: &Geometry) -> Option<Rig> {
    let mut moved = g
        .bones
        .iter()
        .zip(&g.weights)
        .flat_map(|(b, w)| b.iter().zip(w))
        .filter(|(_, w)| **w > 0.0);
    let first = moved.next()?.0;
    if !moved.any(|(b, _)| b != first) {
        return None;
    }
    let metres = |m: &M4| {
        let mut m = *m;
        m[..3].iter_mut().for_each(|r| r[3] /= UNITS_PER_METER);
        m
    };
    Some(Rig {
        names: model.mdl.bones.iter().map(|b| b.name.clone()).collect(),
        parents: model.mdl.bones.iter().map(|b| b.parent).collect(),
        world: model.world.iter().map(metres).collect(),
    })
}

/// One node per mesh (`bodypart|model|mesh|skinref`) and one material per texture of the skin table, with the converted
/// textures.
pub fn write(root: &Path, rel: &str, lod: usize, out: &Path) -> Result<()> {
    let (model, g) = load(root, rel, lod)?;
    let used = model.used_textures();
    let size = match used.len() {
        ..=12 => 1024,
        13..=40 => 512,
        _ => 384,
    };
    let base = asset_base(root, rel);
    let plain = |name: String| Look {
        name,
        base: None,
        normal: None,
        alpha: "OPAQUE",
    };
    let look = |t: &usize| {
        let Some(name) = model.textures.get(*t) else {
            return plain(format!("#{t}"));
        };
        let m = material(&base, &model.cdtextures, name, root);
        let of = |t: &Textures, param: &str| {
            t.iter()
                .find(|t| t.param == param && t.exists)
                .map(|t| root.join(&t.path))
        };
        Look {
            base: of(&m.textures, "$basetexture"),
            normal: of(&m.textures, "$bumpmap").or_else(|| of(&m.textures, "$normalmap")),
            alpha: m.alpha,
            ..plain(m.name)
        }
    };
    let looks: Vec<Look> = used.iter().map(look).collect();
    let normals: Vec<&PathBuf> = looks.iter().filter_map(|l| l.normal.as_ref()).collect();
    let rig = skeleton(&model, &g);
    let node = |m: &super::compiled::Drawn| {
        let (vertices, indices) = compact(&m.indices);
        let pick = |i: &u32| *i as usize;
        let texture = model.skins.first().and_then(|s| s.get(m.skinref)).copied().unwrap_or(0);
        let skin = rig.as_ref().map(|_| {
            let bones = vertices
                .iter()
                .map(pick)
                .flat_map(|i| [g.bones[i][0], g.bones[i][1], g.bones[i][2], 0]);
            let weights = vertices
                .iter()
                .map(pick)
                .flat_map(|i| [g.weights[i][0], g.weights[i][1], g.weights[i][2], 0.0]);
            (bones.collect(), weights.collect())
        });
        let metres = |x: f32| (f64::from(x) / UNITS_PER_METER) as f32;
        Node {
            name: format!("{}|{}|{}|{}", m.bodypart, m.model, m.mesh, m.skinref),
            positions: vertices
                .iter()
                .map(pick)
                .flat_map(|i| g.positions[i].map(metres))
                .collect(),
            normals: vertices.iter().map(pick).flat_map(|i| g.normals[i]).collect(),
            uvs: vertices.iter().map(pick).flat_map(|i| g.uvs[i]).collect(),
            indices,
            material: Some(used.iter().position(|t| *t == texture).unwrap_or(0)),
            skin,
        }
    };
    let nodes: Vec<Node> = g.meshes.iter().map(node).collect();
    anyhow::ensure!(!nodes.is_empty(), "Le modèle n’a pas de géométrie");
    let read = |path: &Path, size: usize| {
        let mut a = read_vtf(path, size)?;
        if normals.iter().any(|n| *n == path) {
            // Source normal maps are Y-down, glTF's are Y-up
            a.px.as_chunks_mut::<4>().0.iter_mut().for_each(|p| p[1] = 255 - p[1]);
        }
        Ok(a)
    };
    preview::scene(&nodes, &looks, out, size, &read, rig.as_ref())
}

/// Triangles drawn on a texture layout, at most.
const MAX_DRAWN: usize = 60_000;
const LINE: [u8; 4] = [80, 220, 255, 190];

/// Part of the segment inside `[0, max]` on both axes.
fn clip(mut a: [f64; 2], mut b: [f64; 2], max: f64) -> Option<([f64; 2], [f64; 2])> {
    for axis in 0..2 {
        for (edge, side) in [(0.0, 1.0), (max, -1.0)] {
            let (da, db) = ((a[axis] - edge) * side, (b[axis] - edge) * side);
            if da < 0.0 && db < 0.0 {
                return None;
            }
            if (da < 0.0) != (db < 0.0) {
                let t = da / (da - db);
                let cut = [a[0] + (b[0] - a[0]) * t, a[1] + (b[1] - a[1]) * t];
                *(if da < 0.0 { &mut a } else { &mut b }) = cut;
            }
        }
    }
    Some((a, b))
}

/// Transparent picture (RGBA) with the wireframe of every mesh that uses `skinref`.
pub fn layout(g: &Geometry, skinref: usize, size: usize) -> Vec<u8> {
    let mut px = vec![0u8; size * size * 4];
    let max = (size - 1) as f64;
    let mut line = |a: [f64; 2], b: [f64; 2]| {
        if !(a.iter().chain(&b).all(|v| v.is_finite())) {
            return;
        }
        let Some((a, b)) = clip(a, b, max) else { return };
        let steps = (b[0] - a[0]).abs().max((b[1] - a[1]).abs()).ceil().max(1.0);
        for i in 0..=steps as usize {
            let t = i as f64 / steps;
            let at = |k: usize| (a[k] + (b[k] - a[k]) * t).round() as usize;
            let o = (at(1) * size + at(0)) * 4;
            px[o..o + 4].copy_from_slice(&LINE);
        }
    };
    for m in g.meshes.iter().filter(|m| m.skinref == skinref) {
        let all = m.indices.as_chunks::<3>().0;
        let drawn = all.iter().step_by(all.len() / MAX_DRAWN + 1);
        // a layout that stays in the first tile, or just left of it, is brought back into it
        let wraps = m.indices.iter().all(|i| g.uvs[*i as usize][0] <= 1.0001);
        for t in drawn {
            let p = t.map(|i| {
                let [u, v] = g.uvs[i as usize].map(f64::from);
                [if wraps { u.rem_euclid(1.0) } else { u } * max, v * max]
            });
            line(p[0], p[1]);
            line(p[1], p[2]);
            line(p[2], p[0]);
        }
    }
    px
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn lines_are_cut_at_the_border() {
        assert_eq!(clip([-10.0, 5.0], [20.0, 5.0], 10.0), Some(([0.0, 5.0], [10.0, 5.0])));
        assert_eq!(clip([-10.0, 5.0], [-1.0, 5.0], 10.0), None);
        assert_eq!(clip([1.0, 1.0], [2.0, 2.0], 10.0), Some(([1.0, 1.0], [2.0, 2.0])));
    }
}
