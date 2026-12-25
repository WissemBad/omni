//! glTF 2.0 (.glb): any game's models for Blender and other tools, next to the Garry's Mod export.
//!
//! One self-contained .glb per model: geometry (Y up, metres), PBR metal/roughness materials (base colour, normal,
//! metallic-roughness, occlusion and emissive rebuilt from the game's own maps, read like every other target does: see
//! `shading`), alpha mode from the material flags, and for skinned models the skeleton and skin weights (bind pose).
//! Written to `<exports>/<source>/gltf/<model path>.glb`.

use std::path::Path;

use anyhow::{Error, Result};
use indexmap::IndexMap;
use omni_formats::gltf::{encode_image, Frame, Glb, MaterialSpec, Prim};
use rayon::prelude::*;

use super::image::{byte, Rgba};
use super::shading::{self, Surface, TextureCache};
use crate::config::Config;
use crate::ir::{Material, Model, SubMesh};
use crate::preview::{material_spec, save};
use crate::sources::{Materials, Source};

/// Bones per vertex of a glTF mesh.
const LINKS: usize = 4;

type Encoded = (Vec<u8>, &'static str);

fn encode(a: &Rgba) -> Result<Encoded> {
    encode_image(&a.px, a.w, a.h, 0, 0).map_err(Error::msg)
}

/// Metallic-roughness map (G rough, B metal) and occlusion map from the shared surface terms.
fn metal_rough(s: &Surface) -> (Rgba, Option<Rgba>) {
    let q = |x: f32| byte(x.clamp(0.0, 1.0) * 255.0 + 0.5);
    let image = |px: Vec<u8>| Rgba { w: s.w, h: s.h, px };
    let mr = s
        .rough
        .iter()
        .zip(&s.metal)
        .flat_map(|(r, m)| [0, q(*r), q(*m), 255])
        .collect();
    let ao = |a: &Vec<f32>| image(a.iter().flat_map(|a| [q(*a), q(*a), q(*a), 255]).collect());
    (image(mr), s.ao.as_ref().map(ao))
}

/// Encoded maps of a material: base, normal, metallic-roughness, occlusion, emissive.
struct Maps {
    images: [Option<Encoded>; 5],
    alpha: &'static str,
    double_sided: bool,
}

/// `None` for an opaque decal layer: it would paint a solid patch over the surface.
fn maps(m: &Material, cache: &TextureCache, size: usize) -> Result<Option<Maps>> {
    let lk = shading::look(m, cache)?;
    if lk.drop() {
        return Ok(None);
    }
    let normal = match m.texture("normal").map(|r| cache.get(&r.key)).transpose()?.flatten() {
        Some(t) => shading::normal(&t, size, false)?,
        None => None,
    };
    let (mr, occlusion) = shading::surface(m, cache, size, &lk)?.map(|s| metal_rough(&s)).unzip();
    let all = [
        Some(lk.albedo(cache, size)?),
        normal,
        mr,
        occlusion.flatten(),
        shading::emissive(m, cache, size)?,
    ];
    let mut images = [const { None }; 5];
    for (out, a) in images.iter_mut().zip(all) {
        *out = a.map(|a| encode(&a)).transpose()?;
    }
    Ok(Some(Maps {
        images,
        alpha: if lk.translucent {
            "BLEND"
        } else if lk.alpha_test {
            "MASK"
        } else {
            "OPAQUE"
        },
        double_sided: m.has("two_sided") || lk.alpha_test,
    }))
}

/// Four influences per vertex: as they are up to four, else the four strongest.
fn influences(sm: &SubMesh) -> Option<(Vec<u16>, Vec<f32>)> {
    let (joints, weights, n) = (sm.joints.as_ref()?, sm.weights.as_ref()?, sm.links.max(1));
    let count = sm.positions.len();
    let (mut j, mut w) = (vec![0u16; count * LINKS], vec![0f32; count * LINKS]);
    for v in 0..count {
        let (from, to) = (v * n, v * LINKS);
        let mut order: Vec<usize> = (from..from + n).collect();
        if n > LINKS {
            order.sort_by(|a, b| weights[*b].total_cmp(&weights[*a]));
            order.truncate(LINKS);
        }
        let kept: f32 = order.iter().map(|k| weights[*k]).sum();
        let scale = if n > LINKS && kept > 0.0 { 1.0 / kept } else { 1.0 };
        for (i, k) in order.into_iter().enumerate() {
            j[to + i] = joints[k];
            w[to + i] = weights[k] * scale;
        }
    }
    Some((j, w))
}

pub fn write(source: &dyn Source, model: &Model, materials: &Materials, out: &Path, size: usize) -> Result<()> {
    let mut g = Glb::new(Frame::FacingZ);
    let cache = TextureCache::new(source);
    let all: Vec<Option<Maps>> = materials
        .par_iter()
        .map(|(_, m)| maps(m, &cache, size))
        .collect::<Result<_>>()?;
    let mut index: IndexMap<&str, Option<usize>> = IndexMap::new();
    for ((key, m), maps) in materials.iter().zip(all) {
        let Some(maps) = maps else {
            index.insert(key, None);
            continue;
        };
        let mut tex = [None; 5];
        for (t, e) in tex.iter_mut().zip(maps.images) {
            *t = e.map(|e| g.add_encoded(&e.0, e.1)).transpose().map_err(Error::msg)?;
        }
        let [base, normal, metal_rough, occlusion, emissive] = tex;
        let (metallic, roughness) = if metal_rough.is_some() { (1.0, 1.0) } else { (0.0, 0.7) };
        let spec = MaterialSpec {
            base,
            normal,
            metal_rough,
            occlusion,
            emissive,
            alpha: maps.alpha.into(),
            double_sided: maps.double_sided,
            metallic,
            roughness,
            ..material_spec(&m.name)
        };
        index.insert(key, Some(g.add_material(&spec).map_err(Error::msg)?));
    }
    let skin = match model.rig.as_deref().filter(|r| model.skinned && !r.names.is_empty()) {
        Some(r) => {
            let world: Vec<f64> = r.world.iter().flatten().flatten().copied().collect();
            Some(g.add_skeleton(&r.names, &r.parents, &world).map_err(Error::msg)?)
        }
        None => None,
    };
    let shown: Vec<&SubMesh> = model
        .submeshes
        .iter()
        .filter(|s| s.indices.len() >= 3 && index.get(s.material_key.as_str()) != Some(&None))
        .collect();
    let bound: Vec<_> = shown.iter().map(|s| influences(s).filter(|_| skin.is_some())).collect();
    let prims: Vec<Prim> = shown
        .iter()
        .zip(&bound)
        .map(|(s, b)| Prim {
            positions: s.positions.as_flattened(),
            normals: s.normals.as_flattened(),
            uvs: s.uvs.as_flattened(),
            indices: &s.indices,
            tangents: s
                .tangents
                .as_ref()
                .filter(|t| t.len() == s.positions.len())
                .map(|t| t.as_flattened()),
            joints: b.as_ref().map(|b| &b.0[..]),
            weights: b.as_ref().map(|b| &b.1[..]),
            material: index.get(s.material_key.as_str()).copied().flatten(),
        })
        .collect();
    let short = model.name.rsplit('/').next().unwrap_or(&model.name);
    let mesh = g.add_mesh(short, &prims).map_err(Error::msg)?;
    g.add_node(short, Some(mesh), skin).map_err(Error::msg)?;
    save(&g, out)
}

/// Write the .glb of one model; returns the model path.
pub fn export(source: &dyn Source, key: &str, cfg: &Config, size: usize) -> Result<String> {
    let (model, mats) = source.load_model(key, 0)?;
    write(
        source,
        &model,
        &mats,
        &cfg.gltf_dir(source.id()).join(format!("{}.glb", model.name)),
        size,
    )?;
    Ok(model.name)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_strongest_influences_are_kept() {
        let sm = |links: usize, joints: Vec<u16>, weights: Vec<f32>| SubMesh {
            positions: vec![[0.0; 3]],
            joints: Some(joints),
            weights: Some(weights),
            links,
            ..Default::default()
        };
        let (j, w) = influences(&sm(2, vec![7, 9], vec![0.25, 0.75])).unwrap();
        assert_eq!((j, w), (vec![7, 9, 0, 0], vec![0.25, 0.75, 0.0, 0.0]));
        let (j, w) = influences(&sm(5, vec![1, 2, 3, 4, 5], vec![0.5, 0.125, 0.0, 0.125, 0.25])).unwrap();
        assert_eq!((j, w), (vec![1, 5, 2, 4], vec![0.5, 0.25, 0.125, 0.125]));
        assert!(influences(&SubMesh::default()).is_none());
    }
}
