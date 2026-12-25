//! Glacier 2 (IO Interactive): 007 First Light and HITMAN World of Assassination.
//!
//! Resources come from an extracted `Assets/Sorted` tree or from the packages of the game, read in place; nothing is ever
//! written to the game. HITMAN differs by the layout of its meshes, materials and texture headers (`hm3`), by the names
//! list and by its characters, whose parts share one geometry file; prop variants (templates) and outfit families belong
//! to 007 First Light only.

mod archive;
mod audio;
mod borg;
mod bytes;
pub mod entity;
mod families;
mod hitman;
pub mod hitman_prepare;
mod hm3;
mod materials;
mod mati;
pub mod outfit;
mod prim;
mod roles;
pub mod schema;
mod slots;
mod textures;
mod variants;

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::{Arc, OnceLock};

use anyhow::{anyhow, bail, Result};
use indexmap::IndexMap;
use omni_formats::{aloc, scan};
use serde_json::{json, Value};

pub use archive::Archive;
pub use slots::{slot_index, slot_of, SLOTS};

use self::entity::EntityReader;
use self::outfit::OutfitResolver;
use self::variants::PropVariants;
use super::{Character, CharacterVariant, Characters, Collision, Materials, Source, Variant};
use crate::catalog::Asset;
use crate::config::{self, Config};
use crate::games::{self, Game};
use crate::ir::{Material, Model, Params, Rig, SoundRef, SubMesh, TextureData};
use crate::memo::Memo;
use crate::naming::{ioi_hash, ioi_hash_hm3, parse_ioi, slug, Names};
use crate::progress::Say;
use crate::setup;
use crate::texcatalog::TextureIndex;
use crate::text::{key, unkey};

pub const BOND_TITLE: &str = "007 First Light";
const AUDIO_TYPES: [&str; 7] = ["WWES", "WWEM", "WWEV", "WBNK", "DLGE", "WSGB", "WSWB"];

pub struct Glacier {
    pub id: String,
    title: String,
    /// HITMAN World of Assassination (HITMAN 3 formats).
    hitman: bool,
    pub config: Arc<Config>,
    pub archive: Archive,
    pub names: Names,
    pub entities: EntityReader,
    pub outfits: OutfitResolver,
    variants: PropVariants,
    /// Playermodel variants and prop skins ask for the same material instances thousands of times.
    materials: Memo<u64, Arc<Material>>,
    class_slots: Memo<u64, Arc<HashMap<String, String>>>,
    shared: OnceLock<HashSet<String>>,
    characters: OnceLock<Arc<Characters>>,
}

impl Glacier {
    /// 007 First Light: its extracted resources, else the packages of the installed game.
    pub fn bond() -> Result<Glacier> {
        let c = config::get();
        let mut archive = Archive::tree(&c.assets_sorted(), &c.cache());
        if archive.is_empty() {
            let game = c.game.as_deref().and_then(setup::game_packages);
            if let Some((_, packages)) = game {
                archive = Archive::packages(&packages, None)?;
            }
        }
        let names = Names::new(c.hash_list(), c.names_db());
        Ok(Glacier::with(games::BUILTIN, BOND_TITLE, false, c, archive, names))
    }

    pub fn hitman(g: &Game) -> Result<Glacier> {
        let Some((_, packages)) = setup::game_packages(Path::new(&g.root)) else {
            bail!("aucun chunk*.rpkg dans {}", g.root);
        };
        let d = hitman_prepare::names_dir(&g.id);
        let title = if g.title.is_empty() {
            "HITMAN World of Assassination"
        } else {
            &g.title
        };
        Ok(Glacier::with(
            &g.id,
            title,
            true,
            config::get(),
            Archive::packages(&packages, Some(hm3::bond_text))?,
            Names::new(d.join("hash_list.txt"), d.join("names.sqlite")),
        ))
    }

    fn with(id: &str, title: &str, hitman: bool, config: Arc<Config>, archive: Archive, names: Names) -> Glacier {
        Glacier {
            id: id.into(),
            title: title.into(),
            hitman,
            config,
            archive,
            names,
            entities: EntityReader::default(),
            outfits: OutfitResolver::default(),
            variants: PropVariants::default(),
            materials: Memo::default(),
            class_slots: Memo::default(),
            shared: OnceLock::new(),
            characters: OnceLock::new(),
        }
    }

    /// Id of a resource, from its game path.
    pub fn hash(&self, path: &str) -> u64 {
        if self.hitman {
            ioi_hash_hm3(path)
        } else {
            ioi_hash(path)
        }
    }

    // ---- catalog ---------------------------------------------------------------------------------------------
    /// Output path of a model, unique across the game: several resources can share a readable path (truncated names,
    /// `^..._dynamic` variants, same leaf in two folders), those get the end of their hash appended.
    pub fn rel_path(&self, h: u64) -> String {
        let shared = self.shared.get_or_init(|| {
            let all: Vec<u64> = self.archive.index("PRIM").keys().copied().collect();
            self.names.prefetch(&all);
            let mut seen = HashSet::new();
            all.iter()
                .map(|h| self.readable(*h))
                .filter(|r| !seen.insert(r.clone()))
                .collect()
        });
        let rel = self.readable(h);
        if shared.contains(&rel) {
            format!("{rel}_{:06x}", h & 0xFF_FFFF)
        } else {
            rel
        }
    }

    fn readable(&self, h: u64) -> String {
        let name = self.names.name(h);
        if name.is_empty() {
            return format!("unnamed/{h:016x}");
        }
        let p = parse_ioi(&name);
        let mut parts: Vec<String> = p.dirs[p.dirs.len().saturating_sub(3)..]
            .iter()
            .map(|d| slug(d, 32))
            .collect();
        if !p.container.is_empty() {
            parts.push(slug(&p.container, 40));
        }
        parts.push(slug(&p.leaf, 40));
        parts.join("/")
    }

    /// (size, skinned, linked) of every mesh. An extracted tree has them in the first bytes of each file; in the packages
    /// that would mean decompressing the whole game, so the name tells (or the skeleton an unnamed mesh refers to).
    fn mesh_heads(&self, all: &[u64]) -> Vec<(u64, bool, bool)> {
        if self.archive.store().is_none() {
            return self
                .archive
                .map(all, |h| {
                    let f = self.archive.file("PRIM", h)?;
                    scan::prim_header(Path::new(&f)).map(|(n, flags)| (n, flags & 0b1000 != 0, flags & 0b100 != 0))
                })
                .into_iter()
                .map(Option::unwrap_or_default)
                .collect();
        }
        let head = |h: &u64| {
            let name = self.names.name(*h);
            let skinned = match name.is_empty() {
                true => self.archive.first_ref("PRIM", *h, "BORG").is_some(),
                false => name.contains(".weightedprim"),
            };
            (self.archive.size("PRIM", *h), skinned, name.contains(".linkedprim"))
        };
        all.iter().map(head).collect()
    }

    // ---- models ----------------------------------------------------------------------------------------------
    /// Full reference list of the mesh; the material index of its parts points into it (skeletons included).
    pub fn material_refs(&self, h: u64) -> Vec<u64> {
        let refs = self.archive.refs("PRIM", h).unwrap_or_default();
        refs.into_iter().map(|r| r.0).collect()
    }

    pub fn model(&self, h: u64, lod: u32) -> Result<(Model, Materials)> {
        let data = self.archive.read("PRIM", h)?;
        let prim = if self.hitman {
            hm3::parse_prim(&data)?
        } else {
            prim::parse(&data)?
        };
        let refs = self.material_refs(h);
        // lod_mask is a bitmask of the levels a mesh belongs to. Take the requested level, or the closest lower one that
        // exists (some objects only have LOD0..1), else the best one available.
        let all = prim.meshes.iter().fold(0, |a, m| a | m.lod_mask);
        let bits: Vec<u32> = (0..8).filter(|b| (all >> b) & 1 != 0).collect();
        let below = bits.iter().rev().find(|b| **b <= lod);
        let level = below.or(bits.first()).copied().unwrap_or(0);
        let weighted = prim.weighted();
        let mut model = Model {
            key: key(h),
            name: self.rel_path(h),
            skinned: weighted,
            lod: level,
            lods: if bits.is_empty() { vec![0] } else { bits },
            rig: if weighted { self.rig(h)? } else { None },
            ..Default::default()
        };
        let mut materials = Materials::new();
        for (i, m) in prim.meshes.into_iter().enumerate() {
            if m.lod_mask != 0 && (m.lod_mask >> level) & 1 == 0 || m.indices.len() < 3 || m.positions.is_empty() {
                continue;
            }
            let mat = refs.get(m.material_id as usize).copied();
            let mat = mat.filter(|r| self.names.type_of(*r) == "MATI" || self.archive.has("MATI", *r));
            let material_key = mat.map(key).unwrap_or_default();
            match mat {
                Some(r) => {
                    materials
                        .entry(material_key.clone())
                        .or_insert_with(|| self.material(r));
                }
                None => model.warnings.push(format!(
                    "mesh {i}: material index {} is not a MATI reference ({} refs)",
                    m.material_id,
                    refs.len()
                )),
            }
            model.submeshes.push(SubMesh {
                uvs: base_coords(m.uvs, materials.get(&material_key)),
                positions: m.positions,
                normals: m.normals,
                indices: m.indices,
                colors: m.colors,
                tangents: Some(m.tangents),
                joints: m.joints.map(|j| j.into_flattened()),
                weights: m.weights.map(|w| w.into_flattened()),
                links: 4,
                material_key,
                lod_mask: m.lod_mask as u32,
                zbias: m.zbias as i32,
            });
        }
        Ok((model, materials))
    }

    /// The part's own skeleton (every weighted mesh refers to one).
    pub fn rig(&self, h: u64) -> Result<Option<Arc<Rig>>> {
        let Some(b) = self.archive.first_ref("PRIM", h, "BORG") else {
            return Ok(None);
        };
        self.rig_of(b).map(Some)
    }

    pub fn rig_of(&self, borg: u64) -> Result<Arc<Rig>> {
        let mut rig = borg::parse(&self.archive.read("BORG", borg)?)?;
        if self.hitman {
            hitman::rename_bones(&mut rig);
        }
        Ok(Arc::new(rig))
    }

    /// Collision resources of a mesh, found by name: `[<prim path>].coll` and `[<prim path>^<leaf>_dynamic.prim].coll`,
    /// the shape used when the object is simulated, which is preferred.
    fn collision_of(&self, h: u64) -> Option<(u64, bool)> {
        let name = self.names.name(h);
        let base = &name[..name.rfind(']')?]; // "[assembly:/.../leaf.prim"
        let leaf = base.rsplit('/').next()?;
        let leaf = leaf.rsplit_once('.').map_or(leaf, |l| l.0);
        let paths = [
            (format!("{base}^{leaf}_dynamic.prim].coll"), true),
            (format!("{base}].coll"), false),
        ];
        paths
            .into_iter()
            .map(|(p, dynamic)| (self.hash(&p), dynamic))
            .find(|(r, _)| self.archive.has("ALOC", *r))
    }

    // ---- characters ------------------------------------------------------------------------------------------
    /// One entry per outfit family of 007 First Light (its variations are bodygroup and skin presets).
    fn bond_characters(&self) -> Characters {
        let file = self.config.cache().join(format!("characters_{}.json", self.id));
        let sig = json!([
            4,
            self.archive.signature("TEMP"),
            self.archive.index("TEMP").len(),
            self.names.signature()
        ]);
        let items = super::cached(&file, &sig, || {
            let mut fam: IndexMap<String, Vec<CharacterVariant>> = IndexMap::new();
            for (f, v, h, name) in self.outfits.outfits(self) {
                // a set lists outfits, it has no mesh of its own
                if !outfit::body_type(&f).is_empty() && !f.starts_with("outfitset_") {
                    fam.entry(f)
                        .or_default()
                        .push(CharacterVariant { v, key: key(h), name });
                }
            }
            let missions = families::known_missions(fam.keys().map(|f| (f.as_str(), outfit::body_type(f))));
            let variations = families::bond_variations(schema::read_enum(self, "bond_outfit_variations").as_ref());
            let mut out: Vec<Character> = fam
                .into_iter()
                .map(|(id, mut variants)| {
                    let body = outfit::body_type(&id).to_string();
                    let s = families::split_family(&id, &body, &missions);
                    variants.sort_by_key(|v| v.v);
                    // the game's own name of this Bond outfit
                    let variation = families::variation_of(&id, &body, &variations)
                        .filter(|_| s.bond)
                        .cloned();
                    let named = variation.as_ref().is_some_and(|v| v.to_lowercase().contains("reward"));
                    Character {
                        title: s.title,
                        kind: s.kind,
                        mission: s.mission,
                        role: s.role,
                        reward: Some(s.reward || named),
                        id,
                        body,
                        variants,
                        variation,
                        path: None,
                    }
                })
                .collect();
            out.sort_by(|a, b| (&a.mission, &a.role, &a.title).cmp(&(&b.mission, &b.role, &b.title)));
            out
        });
        items.into_iter().map(|c| (c.id.clone(), c)).collect()
    }
}

/// UVs through the material's `gm_mBaseCoords`: the base, surface and normal maps of a basic material tile (or shift) by
/// that matrix in the shader. Applied to the mesh so that every target shows the game's texel density instead of one
/// stretched copy. Rows (u: a b c, v: d e f) as stored, the 4th value of each row unused.
fn base_coords(mut uvs: Vec<[f32; 2]>, mat: Option<&Material>) -> Vec<[f32; 2]> {
    let Some(&[a, b, c, _, d, e, f, ..]) = mat.and_then(|m| m.param("gm_mBaseCoords")) else {
        return uvs;
    };
    let identity = (a - 1.0).abs() < 1e-6 && (e - 1.0).abs() < 1e-6 && [b, c, d, f] == [0.0; 4];
    if identity || (a * e - b * d).abs() < 1e-6 {
        return uvs; // nothing to do, or a degenerate matrix that would collapse the UVs
    }
    let [a, b, c, d, e, f] = [a, b, c, d, e, f].map(|x| x as f32);
    for t in &mut uvs {
        let [u, v] = *t;
        *t = [a * u + b * v + c, d * u + e * v + f];
    }
    uvs
}

impl Source for Glacier {
    fn id(&self) -> &str {
        &self.id
    }
    fn title(&self) -> &str {
        &self.title
    }

    fn catalog_rows(&self) -> Result<Vec<Asset>> {
        let all: Vec<u64> = self.archive.index("PRIM").keys().copied().collect();
        self.names.prefetch(&all);
        let heads = self.mesh_heads(&all);
        let row = |(h, (size, skinned, linked)): (&u64, (u64, bool, bool))| {
            let name = self.names.name(*h);
            let dirs = if name.is_empty() {
                Vec::new()
            } else {
                parse_ioi(&name).dirs
            };
            Asset {
                key: key(*h),
                rel: self.rel_path(*h),
                size: size as i64,
                cat: if dirs.is_empty() {
                    "unnamed".into()
                } else {
                    dirs[..dirs.len().min(2)].join("/")
                },
                skinned: skinned.into(),
                linked: linked.into(),
                name,
            }
        };
        Ok(all.iter().zip(heads).map(row).collect())
    }

    fn load_model(&self, k: &str, lod: u32) -> Result<(Model, Materials)> {
        self.model(unkey(k)?, lod)
    }

    fn load_material(&self, k: &str) -> Result<Material> {
        Ok(self.material(unkey(k)?))
    }

    fn load_material_variant(&self, k: &str, params: &Params) -> Result<Material> {
        Ok(self.material_variant(unkey(k)?, params))
    }

    fn load_texture(&self, k: &str) -> Result<Option<TextureData>> {
        self.texture(unkey(k)?)
    }

    fn texture_png(&self, k: &str, channel: &str, max_dim: usize, normal: bool) -> Result<Vec<u8>> {
        self.preview(unkey(k)?, channel, max_dim, normal)
    }

    fn resource_path(&self, k: &str) -> String {
        unkey(k).map(|h| self.names.name(h)).unwrap_or_default()
    }

    fn texture_index(&self, say: Say) -> Result<TextureIndex> {
        self.index_textures(say)
    }

    fn prop_variants(&self, k: &str) -> Result<Vec<Variant>> {
        Ok(match self.hitman {
            true => Vec::new(),
            false => self.variants.get(self, unkey(k)?),
        })
    }

    fn load_collision(&self, k: &str) -> Option<Collision> {
        let (r, dynamic) = self.collision_of(unkey(k).ok()?)?;
        let shapes = aloc::parse(&self.archive.read("ALOC", r).ok()?).ok()?;
        (!shapes.shapes.is_empty()).then_some(Collision {
            shapes,
            resource: key(r),
            dynamic,
        })
    }

    fn characters(&self) -> Arc<Characters> {
        let read = || match self.hitman {
            true => self.hitman_characters(),
            false => self.bond_characters(),
        };
        self.characters.get_or_init(|| Arc::new(read())).clone()
    }

    fn character_name(&self, c: &Character) -> String {
        match self.hitman {
            true => slug(&c.id, 40),
            false => c.id.replace("outfit_", ""),
        }
    }

    fn list_sounds(&self, say: Say, fresh: bool) -> Result<Vec<SoundRef>> {
        let kinds: Vec<Value> = AUDIO_TYPES.iter().map(|k| self.archive.signature(k)).collect();
        let sig = json!([self.archive.root(), kinds, self.names.signature()]).to_string();
        let file = self.config.cache().join(format!("sounds_{}.bin", self.id));
        if let Some(refs) = audio::load(&file, &sig).filter(|_| !fresh) {
            say(&format!("sound list from cache: {} references", refs.len()));
            return Ok(refs);
        }
        let refs = audio::list(self, say);
        if !refs.is_empty() {
            audio::save(&file, &sig, &refs); // an empty list is not kept: names or resources may not be ready yet
        }
        Ok(refs)
    }

    fn read_sound(&self, sound: &SoundRef) -> Result<Vec<u8>> {
        let Some((h, kind)) = sound.file.strip_prefix("rpkg:").and_then(|f| f.split_once('.')) else {
            return sound.read_file();
        };
        let mut d = self.archive.read(kind, unkey(h)?)?;
        if sound.size >= 0 {
            let end = (sound.offset as usize).saturating_add(sound.size as usize).min(d.len());
            d = d
                .get(sound.offset as usize..end)
                .ok_or_else(|| anyhow!("sound out of its resource"))?
                .to_vec();
        }
        Ok(d)
    }

    fn warm_up(&self) {
        self.rel_path(0);
        if !self.hitman {
            self.variants.uses(self);
            self.entities.names(self);
        }
    }

    fn outfits(&self) -> Option<&Glacier> {
        (!self.hitman).then_some(self)
    }

    fn close(&self) {
        self.names.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uvs_follow_the_material_matrix() {
        let mat = |v: [f64; 8]| Material {
            params: [("gm_mBaseCoords".to_string(), v.to_vec())].into_iter().collect(),
            ..Default::default()
        };
        let uv = || vec![[0.5f32, 0.25]];
        assert_eq!(base_coords(uv(), None), uv());
        assert_eq!(base_coords(uv(), Some(&mat([1., 0., 0., 0., 0., 1., 0., 0.]))), uv());
        assert_eq!(base_coords(uv(), Some(&mat([1., 1., 0., 0., 1., 1., 0., 0.]))), uv());
        let tiled = base_coords(uv(), Some(&mat([2., 0., 1., 9., 0., 4., -1., 9.])));
        assert_eq!(tiled, vec![[2.0, 0.0]]);
    }
}
