//! Binary glTF for the web viewer. Material names are exactly the material files, so what is shown keeps a 1:1 link with
//! the export. Geometry uses the frame the viewer was built on; the shareable export (`targets::gltf`) uses the glTF
//! convention instead.

use std::path::{Path, PathBuf};

use anyhow::{Error, Result};
use indexmap::IndexMap;
use omni_formats::gltf::{self, Frame, Glb, MaterialSpec, Prim};
use omni_formats::par::*;

use crate::files;
use crate::ir::{Model, Rig};
use crate::sources::{Materials, Source};
use crate::targets::image::{self, Rgba};
use crate::targets::shading;

/// Colour maps without alpha are stored as JPEG of this quality.
const JPEG: u8 = 88;

pub fn material_spec(name: &str) -> MaterialSpec {
    MaterialSpec {
        name: name.into(),
        base: None,
        normal: None,
        metal_rough: None,
        occlusion: None,
        emissive: None,
        alpha: "OPAQUE".into(),
        cutoff: 0.5,
        double_sided: true,
        metallic: 0.0,
        roughness: 0.7,
    }
}

pub fn save(g: &Glb, out: &Path) -> Result<()> {
    Ok(files::write(out, g.finish("omni").map_err(Error::msg)?)?)
}

/// (encoded image, MIME type)
type Encoded = (Vec<u8>, &'static str);

/// Texture of the game small enough for a preview.
fn game_texture(source: &dyn Source, key: &str, size: usize, normal: bool) -> Option<Encoded> {
    let t = source.load_texture(key).ok()??;
    let a = if normal {
        shading::normal(&t, size, false).ok().flatten()?
    } else {
        image::decode_top(&t, size).ok()?.opaque()
    };
    gltf::encode_image(&a.px, a.w, a.h, size, 0).ok()
}

/// A model of a game with its own textures.
pub fn model(source: &dyn Source, model: &Model, materials: &Materials, out: &Path, size: usize) -> Result<()> {
    let mut g = Glb::new(Frame::Viewer);
    let maps: Vec<[Option<Encoded>; 2]> = materials
        .par_iter()
        .map(|(_, m)| {
            ["base", "normal"].map(|role| {
                let mut refs = m.textures.iter().filter(|t| t.role == role);
                refs.find_map(|t| game_texture(source, &t.key, size, role == "normal"))
            })
        })
        .collect();
    for ((_, m), maps) in materials.iter().zip(maps) {
        let [base, normal] = maps.map(|t| t.map(|(data, mime)| g.add_encoded(&data, mime)).transpose());
        let spec = MaterialSpec {
            base: base.map_err(Error::msg)?,
            normal: normal.map_err(Error::msg)?,
            ..material_spec(&m.name)
        };
        g.add_material(&spec).map_err(Error::msg)?;
    }
    let prims: Vec<Prim> = model
        .submeshes
        .iter()
        .filter(|s| s.indices.len() >= 3)
        .map(|s| Prim {
            positions: s.positions.as_flattened(),
            normals: s.normals.as_flattened(),
            uvs: s.uvs.as_flattened(),
            indices: &s.indices,
            tangents: None,
            joints: None,
            weights: None,
            material: materials.get_index_of(&s.material_key),
        })
        .collect();
    let mesh = g.add_mesh(&model.name, &prims).map_err(Error::msg)?;
    g.add_node(&model.name, Some(mesh), None).map_err(Error::msg)?;
    save(&g, out)
}

/// A mesh with a name the viewer understands (bodygroup option, skin material...). Metres, Z up.
pub struct Node {
    pub name: String,
    pub positions: Vec<f32>,
    pub normals: Vec<f32>,
    pub uvs: Vec<f32>,
    pub indices: Vec<u32>,
    pub material: Option<usize>,
    /// Four bones and weights per vertex, when the scene has a skeleton.
    pub skin: Option<(Vec<u16>, Vec<f32>)>,
}

/// A material, maybe one that no node uses yet (other skins).
#[derive(Clone, Debug, PartialEq)]
pub struct Look {
    pub name: String,
    pub base: Option<PathBuf>,
    pub normal: Option<PathBuf>,
    /// OPAQUE, MASK or BLEND.
    pub alpha: &'static str,
}

/// Named nodes, their materials, and the skeleton that moves those with a skin. `read(path, size)` gives a texture;
/// those shared by several materials are stored once, and one that cannot be read leaves its material plain.
pub fn scene(
    nodes: &[Node],
    looks: &[Look],
    out: &Path,
    size: usize,
    read: &(dyn Fn(&Path, usize) -> Result<Rgba> + Sync),
    skeleton: Option<&Rig>,
) -> Result<()> {
    let mut g = Glb::new(Frame::Viewer);
    let skin = skeleton
        .map(|r| {
            let world: Vec<f64> = r.world.iter().flatten().flatten().copied().collect();
            g.add_skeleton(&r.names, &r.parents, &world)
        })
        .transpose()
        .map_err(Error::msg)?;
    let mut textures: IndexMap<(&Path, bool), Option<usize>> = IndexMap::new();
    for l in looks {
        textures.extend(l.base.as_deref().map(|p| ((p, l.alpha != "OPAQUE"), None)));
        textures.extend(l.normal.as_deref().map(|p| ((p, false), None)));
    }
    let encoded: Vec<Option<Encoded>> = textures
        .par_iter()
        .map(|((path, alpha), _)| {
            let a = read(path, size).ok()?;
            gltf::encode_image(&a.px, a.w, a.h, size, if *alpha { 0 } else { JPEG }).ok()
        })
        .collect();
    for (slot, e) in textures.values_mut().zip(encoded) {
        *slot = e
            .map(|(data, mime)| g.add_encoded(&data, mime))
            .transpose()
            .map_err(Error::msg)?;
    }
    for l in looks {
        let of = |p: &Option<PathBuf>, alpha: bool| textures.get(&(p.as_deref()?, alpha)).copied().flatten();
        let spec = MaterialSpec {
            base: of(&l.base, l.alpha != "OPAQUE"),
            normal: of(&l.normal, false),
            alpha: l.alpha.into(),
            ..material_spec(&l.name)
        };
        g.add_material(&spec).map_err(Error::msg)?;
    }
    for n in nodes {
        let skinned = n.skin.as_ref().filter(|_| skin.is_some());
        let prim = Prim {
            positions: &n.positions,
            normals: &n.normals,
            uvs: &n.uvs,
            indices: &n.indices,
            tangents: None,
            joints: skinned.map(|s| &s.0[..]),
            weights: skinned.map(|s| &s.1[..]),
            material: n.material,
        };
        let mesh = g.add_mesh(&n.name, &[prim]).map_err(Error::msg)?;
        g.add_node(&n.name, Some(mesh), skin.filter(|_| skinned.is_some()))
            .map_err(Error::msg)?;
    }
    save(&g, out)
}
