//! Unreal Engine 5 games (any game: identified from its folder by `games`).
//!
//! Keys are the 64-bit package ids the IoStore containers index packages by. Everything is read in place from the game's
//! containers; this module only maps Unreal's assets onto omni's neutral representation:
//!
//! * StaticMesh / SkeletalMesh: a model (one part per LOD section). Skeletal meshes carry a skeleton, so they convert as
//!   statues among the props and as playermodels among the characters.
//! * Material / MaterialInstanceConstant: texture parameters (instance chain, then the base material's own textures), roles
//!   from parameter and texture names, blend mode and two-sidedness.
//! * Texture2D: BC1/3/4/5/7 kept, anything else converted to RGBA8.
//! * SoundWave: read when exported (Bink Audio decoded natively).

pub mod game;
pub mod prepare;
mod roles;
mod skeleton;

use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, bail, Result};
use omni_formats::unreal::mesh::{Lod, Section};
use omni_formats::unreal::props::Value;
use omni_formats::{texture, vtf};
use parking_lot::Mutex;
use rayon::prelude::*;
use serde_json::{json, Value as Json};

use self::game::{package_of, prop, Reader, Row};
use self::skeleton::{apply, M3, MIRROR};
use super::{cached, Character, CharacterVariant, Characters, Materials, Source};
use crate::catalog::Asset;
use crate::config;
use crate::games::Game;
use crate::ir::{Material, Model, Params, Rig, SoundRef, SubMesh, TextureData, TextureRef};
use crate::memo::Memo;
use crate::naming::slug;
use crate::progress::Say;
use crate::targets::source::humanoid::{canonical_names, is_humanoid};
use crate::texcatalog::{MaterialRow, TextureIndex, TextureRow};
use crate::text::{key, rx, unkey};

const MESHES: [&str; 2] = ["StaticMesh", "SkeletalMesh"];
const MATERIALS: [&str; 2] = ["MaterialInstanceConstant", "Material"];
/// Slots of the textures a base material refers to by default.
const DEFAULT: &str = "default:";

rx!(rx_prefix, "(?i)^(skm?|sk|mesh)_");

pub struct Unreal {
    info: Game,
    index: Mutex<HashMap<String, Arc<Vec<Row>>>>,
    /// package id -> (skeletal, output path) of every mesh
    meshes: OnceLock<HashMap<u64, (bool, String)>>,
    textures: OnceLock<HashSet<String>>,
    materials: Memo<u64, Arc<Material>>,
    characters: OnceLock<Arc<Characters>>,
}

/// Parts of a package path, and whether it belongs to the game (else to the engine or a plugin).
fn parts(path: &str) -> (bool, Vec<&str>) {
    let mut p: Vec<&str> = path.split('/').filter(|p| !p.is_empty()).collect();
    let own = p.first().is_some_and(|f| f.eq_ignore_ascii_case("game"));
    if own {
        p.remove(0);
    } else {
        p.insert(0, "engine");
    }
    (own, p)
}

fn leaf(path: &str) -> &str {
    path.rsplit('/').next().unwrap_or(path)
}

fn readable(path: &str) -> String {
    let (_, p) = parts(path);
    let Some((last, dirs)) = p.split_last() else {
        return "unnamed".into();
    };
    let mut out: Vec<String> = dirs[dirs.len().saturating_sub(3)..]
        .iter()
        .map(|d| slug(d, 32))
        .collect();
    out.push(slug(last, 48));
    out.join("/")
}

fn category(path: &str) -> String {
    let (own, p) = parts(path);
    match (own, p.as_slice()) {
        (true, [a, b, _, ..]) => format!("{a}/{b}"),
        (true, [a, _]) => (*a).into(),
        (true, _) => "game".into(),
        (false, p) => format!("~moteur/{}", p.get(1).unwrap_or(&"?")),
    }
}

/// What the instances of a material say, from the instance up to its base material.
#[derive(Default)]
struct Chain {
    /// (slot, texture)
    textures: Vec<(String, String)>,
    params: Params,
    blend: Option<String>,
    two_sided: Option<bool>,
    domain: String,
    base: String,
}

impl Unreal {
    pub fn open(g: &Game) -> Unreal {
        Unreal {
            info: g.clone(),
            index: Mutex::default(),
            meshes: OnceLock::new(),
            textures: OnceLock::new(),
            materials: Memo::default(),
            characters: OnceLock::new(),
        }
    }

    fn reader(&self) -> Result<Arc<Reader>> {
        game::open(&self.info)
    }

    fn file(&self, name: &str) -> PathBuf {
        config::get().game_dir(&self.info.id).join(name)
    }

    fn signature(&self) -> Json {
        json!([prepare::signature(&self.info), 2])
    }

    fn path_of(&self, h: u64) -> Result<String> {
        let r = self.reader()?;
        r.package_path(h)
            .map(String::from)
            .ok_or_else(|| anyhow!("package {} introuvable", key(h)))
    }

    /// Exports of a class, cached on disk until the containers change.
    pub fn index(&self, class: &str) -> Result<Arc<Vec<Row>>> {
        if let Some(r) = self.index.lock().get(class) {
            return Ok(r.clone());
        }
        let reader = self.reader()?;
        let file = self.file(&format!("index_{class}.json"));
        let rows = Arc::new(cached(&file, &self.signature(), || reader.index(class)));
        self.index.lock().insert(class.into(), rows.clone());
        Ok(rows)
    }

    fn meshes(&self) -> Result<&HashMap<u64, (bool, String)>> {
        if let Some(m) = self.meshes.get() {
            return Ok(m);
        }
        let r = self.reader()?;
        let (mut all, mut count) = (Vec::new(), HashMap::<String, usize>::new());
        for class in MESHES {
            for row in self.index(class)?.iter() {
                let rel = readable(&row.0);
                *count.entry(rel.clone()).or_default() += 1;
                all.extend(r.package_id(&row.0).map(|id| (id, class == "SkeletalMesh", rel)));
            }
        }
        let own = |(id, skeletal, rel): (u64, bool, String)| match count[&rel] {
            1 => (id, (skeletal, rel)),
            _ => (id, (skeletal, format!("{rel}_{:06x}", id & 0xFF_FFFF))),
        };
        let all = all.into_iter().map(own).collect();
        Ok(self.meshes.get_or_init(|| all))
    }

    // ---- materials -------------------------------------------------------------------------------------------
    fn is_texture(&self, path: &str) -> bool {
        let all = self.textures.get_or_init(|| {
            let rows = self.index("Texture2D").unwrap_or_default();
            rows.iter().map(|r| r.0.to_lowercase()).collect()
        });
        all.contains(&path.to_lowercase())
    }

    fn chain(&self, r: &Reader, path: &str) -> Chain {
        let mut c = Chain::default();
        let mut seen = HashSet::new();
        let mut cur = Some(path.to_string());
        for _ in 0..10 {
            let Some(path) = cur.clone() else { break };
            let Ok((e, props)) = r.properties(&path, None) else {
                break;
            };
            let object = |v: Option<&Value>| r.object(&e.pkg, v?.as_object()?);
            let truthy = |v: Option<&Value>| v.and_then(Value::as_i64).is_some_and(|v| v != 0);
            let list = |name: &str| prop(&props, name).map_or(&[][..], Value::as_array);
            let name_of = |p: &Value| Some(p.field("ParameterInfo")?.field("Name")?.as_str()?.to_string());
            let instance = e.class == "MaterialInstanceConstant"
                || prop(&props, "TextureParameterValues").is_some()
                || prop(&props, "Parent").is_some();
            if !instance {
                // base material: its blend mode and the textures its package refers to (sampler defaults)
                let blend = prop(&props, "BlendMode")
                    .and_then(Value::as_str)
                    .unwrap_or("BLEND_Opaque");
                c.blend.get_or_insert(blend.into());
                c.two_sided.get_or_insert(truthy(prop(&props, "TwoSided")));
                c.domain = prop(&props, "MaterialDomain")
                    .and_then(Value::as_str)
                    .unwrap_or("")
                    .into();
                for t in r.imports(&path).unwrap_or_default() {
                    if self.is_texture(&t) && seen.insert(leaf(&t).to_string()) {
                        c.textures.push((format!("{DEFAULT}{}", leaf(&t)), t));
                    }
                }
                break;
            }
            for p in list("TextureParameterValues") {
                let name = name_of(p).filter(|n| !n.is_empty()).unwrap_or_else(|| "texture".into());
                let value = object(p.field("ParameterValue")).filter(|v| !v.is_empty());
                if let Some(v) = value.filter(|_| !seen.contains(&name)) {
                    c.textures.push((name.clone(), package_of(&v).into()));
                    seen.insert(name);
                }
            }
            for p in list("ScalarParameterValues")
                .iter()
                .chain(list("VectorParameterValues"))
            {
                let value = match p.field("ParameterValue") {
                    Some(Value::Floats(v)) => Some(v.clone()),
                    Some(v) => v.as_f64().map(|v| vec![v]),
                    None => None,
                };
                let name = name_of(p).filter(|n| !n.is_empty() && !c.params.contains_key(n));
                if let Some((n, v)) = name.zip(value) {
                    c.params.insert(n, v);
                }
            }
            if let Some(o) = prop(&props, "BasePropertyOverrides") {
                if truthy(o.field("bOverride_BlendMode")) {
                    let blend = o.field("BlendMode").and_then(Value::as_str).unwrap_or("");
                    c.blend.get_or_insert(blend.into());
                }
                if truthy(o.field("bOverride_TwoSided")) {
                    c.two_sided.get_or_insert(truthy(o.field("TwoSided")));
                }
            }
            cur = object(prop(&props, "Parent")).map(|p| package_of(&p).into());
        }
        c.base = cur.unwrap_or_default();
        c
    }

    fn material(&self, h: u64) -> Material {
        (*self.materials.get(&h, || Arc::new(self.read_material(h)))).clone()
    }

    fn read_material(&self, h: u64) -> Material {
        let k = key(h);
        let short = &k.to_lowercase()[10..];
        let (Ok(r), Ok(path)) = (self.reader(), self.path_of(h)) else {
            return Material {
                name: format!("mat_{short}"),
                flags: ["missing".to_string()].into(),
                key: k,
                ..Default::default()
            };
        };
        let c = self.chain(&r, &path);
        let mut mat = Material {
            name: format!("{}_{short}", slug(leaf(&path), 36)),
            key: k,
            source_name: path,
            params: c.params,
            ..Default::default()
        };
        let mut taken = HashSet::new();
        for (slot, path) in &c.textures {
            let Some(id) = r.package_id(path) else {
                continue;
            };
            let default = slot.starts_with(DEFAULT);
            let bc5 = r.texture_info(path).is_some_and(|i| i.format == "PF_BC5");
            let mut role = roles::role_of(if default { "" } else { slot }, path, bc5);
            if default && taken.contains(role) {
                continue; // the instance already sets this role
            }
            if taken.contains(role) && ["base", "normal", "orm"].contains(&role) {
                role = if role == "normal" { "detail_normal" } else { "other" };
            }
            if role == "other" && !default {
                mat.unknown_slots.push(slot.clone()); // a base material's own sampler defaults are not slots
            }
            taken.insert(role);
            mat.textures.push(TextureRef {
                role: role.into(),
                slot: if role == "orm" {
                    roles::packed_order(path)
                } else {
                    slot.clone()
                },
                key: key(id),
                channels: String::new(),
            });
        }
        if mat.texture("base").is_none() {
            // a texture nothing names (painting, trim sheet...) is the colour when the material has none
            if let Some(t) = mat.textures.iter_mut().find(|t| t.role == "other") {
                t.role = "base".into();
                if let Some(i) = mat.unknown_slots.iter().position(|s| *s == t.slot) {
                    mat.unknown_slots.remove(i);
                }
            }
        }
        let mut flag = |f: &str| {
            mat.flags.insert(f.into());
        };
        let blend = c.blend.unwrap_or_default();
        let ends = |list: &[&str]| list.iter().any(|x| blend.ends_with(x));
        if ends(&["Masked"]) {
            flag("alpha_test");
        } else if ends(&["Translucent", "Additive", "Modulate", "AlphaComposite"]) {
            flag("translucent");
        }
        if c.two_sided == Some(true) {
            flag("two_sided");
        }
        if c.domain.ends_with("DeferredDecal") {
            flag("decal");
        }
        if !c.base.is_empty() {
            flag(&format!("class:{}", slug(leaf(&c.base), 40)));
        }
        mat
    }
}

/// The part of a level of detail one material covers. `bones`: number of bones of the skeleton.
fn section(lod: &Lod, s: &Section, frame: &M3, bones: Option<usize>) -> Option<SubMesh> {
    let first = (s.first_index as usize).min(lod.indices.len());
    let end = first
        .saturating_add(s.num_triangles as usize * 3)
        .min(lod.indices.len());
    let tri = &lod.indices[first..end];
    let n = lod.positions.len() / 3;
    if tri.len() < 3 || tri.iter().any(|i| *i as usize >= n) {
        return None;
    }
    // only the vertices this part uses, in their order
    let mut at = vec![u32::MAX; n];
    tri.iter().for_each(|i| at[*i as usize] = 0);
    let used: Vec<usize> = (0..n).filter(|i| at[*i] == 0).collect();
    for (new, old) in used.iter().enumerate() {
        at[*old] = new as u32;
    }
    let vector = |list: &[f32], i: usize| apply(frame, [list[i], list[i + 1], list[i + 2]].map(f64::from));
    let single = |v: [f64; 3]| v.map(|x| x as f32);
    let (normals, tangents) = (lod.normals.len() == 3 * n, lod.tangents.len() == 4 * n);
    let uv = lod.uvs.first().filter(|u| u.len() >= 2 * n);
    let skin = bones.filter(|_| lod.influences > 0).map(|bones| {
        let links = lod.influences;
        let map = if s.bone_map.is_empty() { &[0][..] } else { &s.bone_map };
        let (mut joints, mut weights) = (Vec::new(), Vec::new());
        for i in &used {
            let of = i * links..(i + 1) * links;
            let mut v: Vec<(u16, f32)> = lod.bone_indices[of.clone()]
                .iter()
                .zip(&lod.bone_weights[of])
                .map(|(b, w)| (map[(*b as usize).min(map.len() - 1)], *w as f32))
                .collect();
            v.sort_by(|a, b| b.1.total_cmp(&a.1));
            v.resize(4, (0, 0.0));
            let total: f32 = v.iter().map(|x| x.1).sum();
            for (b, w) in v {
                joints.push(b.min(bones.saturating_sub(1) as u16));
                weights.push(if total > 0.0 { w / total } else { 0.0 });
            }
        }
        (joints, weights)
    });
    let (joints, weights) = skin.unzip();
    Some(SubMesh {
        positions: used
            .iter()
            .map(|i| single(vector(&lod.positions, 3 * i).map(|x| x * 0.01)))
            .collect(),
        normals: used
            .iter()
            .map(|i| {
                if normals {
                    single(vector(&lod.normals, 3 * i))
                } else {
                    [0.0; 3]
                }
            })
            .collect(),
        uvs: used
            .iter()
            .map(|i| uv.map_or([0.0; 2], |u| [u[2 * i], u[2 * i + 1]]))
            .collect(),
        indices: tri.iter().map(|i| at[*i as usize]).collect(),
        colors: (lod.colors.len() == 4 * n).then(|| {
            used.iter()
                .map(|i| std::array::from_fn(|k| lod.colors[4 * i + k]))
                .collect()
        }),
        tangents: tangents.then(|| {
            let of = |i: &usize| {
                let [x, y, z] = single(vector(&lod.tangents, 4 * i));
                [x, y, z, -lod.tangents[4 * i + 3]] // the frame is mirrored
            };
            used.iter().map(of).collect()
        }),
        joints,
        weights,
        links: 4,
        ..Default::default()
    })
}

impl Source for Unreal {
    fn id(&self) -> &str {
        &self.info.id
    }
    fn title(&self) -> &str {
        if self.info.title.is_empty() {
            &self.info.id
        } else {
            &self.info.title
        }
    }

    fn catalog_rows(&self) -> Result<Vec<Asset>> {
        let (r, meshes) = (self.reader()?, self.meshes()?);
        let mut out = Vec::new();
        for class in MESHES {
            for Row(path, _, _, size) in self.index(class)?.iter() {
                let Some(id) = r.package_id(path) else {
                    continue;
                };
                out.push(Asset {
                    key: key(id),
                    rel: meshes.get(&id).map_or_else(|| readable(path), |m| m.1.clone()),
                    size: *size as i64,
                    cat: category(path),
                    skinned: (class == "SkeletalMesh").into(),
                    linked: 0,
                    name: path.clone(),
                });
            }
        }
        Ok(out)
    }

    fn load_model(&self, k: &str, lod: u32) -> Result<(Model, Materials)> {
        let h = unkey(k)?;
        let (r, path) = (self.reader()?, self.path_of(h)?);
        let (skeletal, name) = match self.meshes()?.get(&h) {
            Some((s, rel)) => (*s, rel.clone()),
            None => (false, readable(&path)),
        };
        let (mesh, slots) = r.mesh(&path, skeletal, lod as usize + 1)?;
        let lods: Vec<u32> = (0..mesh.lods.len())
            .filter(|i| !mesh.lods[*i].positions.is_empty())
            .map(|i| i as u32)
            .collect();
        let Some(level) = lods.iter().rev().find(|l| **l <= lod).or(lods.first()).copied() else {
            bail!("no geometry in any level of detail");
        };
        let (mut frame, mut rig) = (MIRROR, None);
        if skeletal && !mesh.bones.is_empty() {
            frame = skeleton::frame(&mesh.bones);
            rig = Some(skeleton::rig(&mesh.bones, &frame));
        }
        let bones = skeletal.then(|| rig.as_ref().map_or(0, |r: &Rig| r.names.len()));
        let mut model = Model {
            key: key(h),
            name,
            skinned: skeletal,
            rig: rig.map(Arc::new),
            lod: level,
            lods,
            ..Default::default()
        };
        let mut materials = Materials::new();
        let data = &mesh.lods[level as usize];
        for (i, s) in data.sections.iter().enumerate() {
            let Some(mut part) = section(data, s, &frame, bones) else {
                continue;
            };
            let slot = usize::try_from(s.material).ok().and_then(|m| slots.get(m)?.as_deref());
            match slot.and_then(|m| r.package_id(package_of(m))) {
                Some(m) => {
                    part.material_key = key(m);
                    materials.entry(key(m)).or_insert_with(|| self.material(m));
                }
                None => {
                    model
                        .warnings
                        .push(format!("section {i}: material slot {} has no material", s.material));
                }
            }
            model.submeshes.push(part);
        }
        Ok((model, materials))
    }

    fn load_material(&self, k: &str) -> Result<Material> {
        Ok(self.material(unkey(k)?))
    }

    fn load_texture(&self, k: &str) -> Result<Option<TextureData>> {
        let h = unkey(k)?;
        let read = self.path_of(h).and_then(|p| self.reader()?.texture(&p, 0));
        let Ok((fmt, mips)) = read else {
            return Ok(None);
        };
        Ok(mips.first().map(|m| (m.0, m.1)).map(|(width, height)| TextureData {
            key: key(h),
            fmt: fmt.into(),
            width,
            height,
            mips,
        }))
    }

    fn texture_png(&self, k: &str, channel: &str, max_dim: usize, normal: bool) -> Result<Vec<u8>> {
        let (fmt, mips) = self.reader()?.texture(&self.path_of(unkey(k)?)?, max_dim as u32)?;
        let (w, h, data) = mips.first().ok_or_else(|| anyhow!("texture {k}: no pixel data"))?;
        let mut px = texture::to_rgba(fmt, *w, *h, data).map_err(|e| anyhow!(e))?;
        if normal && texture::two_channel(fmt) {
            texture::normal_map(&mut px, true, false);
        }
        vtf::png(&px, *w as usize, *h as usize, channel, max_dim).map_err(|e| anyhow!(e))
    }

    fn texture_index(&self, say: Say) -> Result<TextureIndex> {
        let r = self.reader()?;
        let mut out = TextureIndex::default();
        let textures = self.index("Texture2D")?;
        let infos: Vec<_> = textures.par_iter().map(|t| r.texture_info(&t.0)).collect();
        say(&format!("{} textures read", textures.len()));

        let mut paths = Vec::new();
        for class in MATERIALS {
            paths.extend(self.index(class)?.iter().filter_map(|m| r.package_id(&m.0)));
        }
        let mut first: HashMap<String, String> = HashMap::new();
        for m in paths.par_iter().map(|h| self.material(*h)).collect::<Vec<_>>() {
            for t in m.textures.iter() {
                first.entry(t.key.clone()).or_insert_with(|| t.role.clone());
                out.tex_mat
                    .push((t.key.clone(), m.key.clone(), t.slot.clone(), t.role.clone()));
            }
            out.materials.push(MaterialRow {
                cls: m.family().into(),
                key: m.key,
                name: m.name,
                source: m.source_name,
            });
        }
        say(&format!(
            "{} materials, {} texture slots",
            out.materials.len(),
            out.tex_mat.len()
        ));

        for class in MESHES {
            let rows = self.index(class)?;
            let links = rows.par_iter().map(|row| {
                let slots = r.mesh_materials(&row.0, class == "SkeletalMesh").unwrap_or_default();
                let used = slots.iter().flatten().filter_map(|m| r.package_id(package_of(m)));
                let mesh = r.package_id(&row.0);
                used.filter_map(|m| Some((key(m), key(mesh?)))).collect::<Vec<_>>()
            });
            out.mat_model.extend(links.collect::<Vec<_>>().into_iter().flatten());
        }
        say(&format!("{} mesh/material links", out.mat_model.len()));

        for (row, info) in textures.iter().zip(infos) {
            let Some(id) = r.package_id(&row.0) else {
                continue;
            };
            let k = key(id);
            let (format, width, height, mips, bytes) = info.map_or(("?".into(), 0, 0, 0, 0), |i| {
                (i.format, i.width, i.height, i.mips, i.bytes)
            });
            let fmt = match format.as_str() {
                "PF_DXT1" => "BC1",
                "PF_DXT3" => "BC2",
                "PF_DXT5" => "BC3",
                f => f.strip_prefix("PF_").unwrap_or(f),
            };
            let dirs: Vec<&str> = row.0.split('/').filter(|p| !p.is_empty()).collect();
            let dirs = &dirs[..dirs.len().saturating_sub(1)];
            let folder = dirs[dirs.len().saturating_sub(3)..].join("/");
            let role = first.get(&k).cloned();
            out.textures.push(TextureRow {
                role: role.unwrap_or_else(|| roles::role_of("", &row.0, fmt == "BC5").into()),
                key: k,
                name: leaf(&row.0).into(),
                folder: if folder.is_empty() { "misc".into() } else { folder },
                fmt: fmt.into(),
                width,
                height,
                mips,
                bytes,
                named: true,
            });
        }
        Ok(out)
    }

    /// One entry per humanoid skeletal mesh.
    fn characters(&self) -> Arc<Characters> {
        let read = || -> Result<Characters> {
            let r = self.reader()?;
            let rows = self.index("SkeletalMesh")?;
            let one = |row: &Row| {
                let m = r.mesh(&row.0, true, 0).ok()?.0;
                let names: Vec<String> = m.bones.iter().map(|b| b.name.clone()).collect();
                let parents: Vec<i64> = m.bones.iter().map(|b| b.parent as i64).collect();
                if !is_humanoid(&canonical_names(&names, &parents, None)) {
                    return None;
                }
                let (id, name) = (key(r.package_id(&row.0)?), leaf(&row.0));
                let title = rx_prefix().replace(name, "").replace('_', " ").trim().to_string();
                Some(Character {
                    title: if title.is_empty() { name.into() } else { title },
                    kind: "character".into(),
                    mission: row.0.rsplit('/').nth(1).unwrap_or("").into(),
                    body: "male".into(),
                    variants: vec![CharacterVariant {
                        v: 0,
                        key: id.clone(),
                        name: name.into(),
                    }],
                    path: Some(row.0.clone()),
                    id,
                    ..Default::default()
                })
            };
            let items = cached(&self.file("characters.json"), &json!([self.signature(), 2]), || {
                rows.par_iter().filter_map(one).collect()
            });
            Ok(items.into_iter().map(|c| (c.id.clone(), c)).collect())
        };
        self.characters
            .get_or_init(|| {
                Arc::new(read().unwrap_or_else(|e| {
                    log::warn!("{}: characters: {e:#}", self.info.id);
                    Characters::new()
                }))
            })
            .clone()
    }

    fn list_sounds(&self, say: Say, _fresh: bool) -> Result<Vec<SoundRef>> {
        let rows = self.index("SoundWave")?;
        let sound = |row: &Row| {
            let (_, p) = parts(&row.0);
            let rel: Vec<String> = p.iter().map(|x| slug(x, 60)).collect();
            let mut names = row.0.split('/').filter(|x| !x.is_empty()).rev();
            let (title, album) = (names.next().unwrap_or(""), names.next().unwrap_or(""));
            let tags = [("title", title), ("album", album), ("genre", "sound")];
            SoundRef {
                path: if rel.is_empty() { "sound".into() } else { rel.join("/") },
                file: row.0.clone(),
                size: -1,
                source_id: format!("UE:{}", row.0),
                priority: 1,
                meta: tags.map(|(k, v)| (k.to_string(), v.to_string())).into_iter().collect(),
                ..Default::default()
            }
        };
        say(&format!("{} sound waves", rows.len()));
        Ok(rows.iter().map(sound).collect())
    }

    fn read_sound(&self, sound: &SoundRef) -> Result<Vec<u8>> {
        self.reader()?.sound(&sound.file)
    }

    fn warm_up(&self) {
        if let Err(e) = self.meshes() {
            log::warn!("{}: {e:#}", self.info.id);
        }
        self.is_texture("");
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn paths_and_categories() {
        assert_eq!(readable("/Game/A/B/C/D/SM_Chair"), "b/c/d/sm_chair");
        assert_eq!(readable("/Engine/Basic/Cube"), "engine/engine/basic/cube");
        assert_eq!(category("/Game/Props/Chairs/SM"), "Props/Chairs");
        assert_eq!(category("/Game/Props/SM"), "Props");
        assert_eq!(category("/Game/SM"), "game");
        assert_eq!(category("/Engine/Basic/Cube"), "~moteur/Engine");
    }

    #[test]
    fn a_section_keeps_only_its_vertices() {
        let lod = Lod {
            positions: vec![9.0, 9.0, 9.0, 100.0, 0.0, 0.0, 0.0, 100.0, 0.0, 0.0, 0.0, 100.0],
            indices: vec![0, 0, 0, 3, 1, 2],
            influences: 2,
            bone_indices: vec![0, 0, 0, 1, 1, 0, 9, 0],
            bone_weights: vec![0, 0, 51, 204, 255, 0, 0, 0],
            ..Default::default()
        };
        let s = Section {
            first_index: 3,
            num_triangles: 1,
            bone_map: vec![4, 7],
            ..Default::default()
        };
        let m = section(&lod, &s, &MIRROR, Some(8)).unwrap();
        assert_eq!(m.indices, [2, 0, 1]);
        assert_eq!(m.positions, [[1.0, 0.0, 0.0], [0.0, -1.0, 0.0], [0.0, 0.0, 1.0]]);
        assert_eq!(m.joints.unwrap()[..8], [7, 4, 0, 0, 7, 4, 0, 0]);
        assert_eq!(m.weights.unwrap()[..6], [0.8, 0.2, 0.0, 0.0, 1.0, 0.0]);
        let bad = Section {
            num_triangles: 1,
            ..Default::default()
        };
        let broken = Lod {
            indices: vec![0, 1, 50],
            ..lod
        };
        assert!(section(&broken, &bad, &MIRROR, None).is_none());
    }
}
