//! Player models from game outfits: one GMod model per outfit family.
//!
//! The variations of an outfit family (`outfit_<name>_v0`, `_v1` ...) become:
//!
//! * bodygroups - every mesh worn by at least one variation is a bodygroup option. Meshes are sorted by body region
//!   (head, hair, headwear, vest, torso, back, arms, hands, legs, feet, accessories); in a region, meshes that are never
//!   worn together are alternatives of one bodygroup, meshes worn together (shirt under a jacket) get separate
//!   bodygroups. A bodygroup gets a "none" option when some variation has nothing there. Meshes worn by every variation
//!   go in the always-visible body.
//! * skins - one per distinct set of colours/materials. Each material slot of each mesh is its own Source material (skin
//!   tables remap materials by name), and every skin family maps it to the material instance and parameter values of that
//!   variation (game material overwrites + outfit colours, see `sources::glacier::outfit`).
//! * presets - the bodygroup values + skin reproducing each game variation, saved next to the model (`<name>.json`) and
//!   used by the previewer.
//!
//! [`prepare`] does everything up to the converted materials and posed meshes; [`build`] compiles that plan and
//! [`export_preview`] shows it, so the preview is exactly what GMod gets.

use std::collections::{BTreeSet, HashMap, HashSet};
use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use indexmap::{IndexMap, IndexSet};
use serde_json::{json, Map, Value};

use super::character::{
    self, load_parts, model_path, visible, Bodies, BodyGroup, CharacterOptions, CharacterResult, Job, Preview,
};
use super::materials;
use super::playermodel::{Body, Fitted, Part, Template};
use crate::config::Config;
use crate::files;
use crate::ir::Params;
use crate::naming::slug;
use crate::progress::Cancel;
use crate::sources::glacier::outfit::{Outfit, Slot};
use crate::sources::glacier::{slot_index, Glacier, SLOTS};
use crate::sources::Source;
use crate::targets::shading::TextureCache;
use crate::text::{key, round_to, unkey};

/// studiomdl MAXSTUDIOSKINS
const MAX_SKINS: usize = 32;
/// studiomdl: "Too many materials used, max 128"
const MAX_MATERIALS: usize = 128;

pub fn short(text: &str, n: usize) -> String {
    let s = slug(text, n);
    let s = s.trim_matches('_');
    if s.is_empty() {
        "x".into()
    } else {
        s.into()
    }
}

/// One mesh of the family.
struct Piece {
    prim: u64,
    label: String,
    /// The body slot: the game's catalogue folder first, its name when the folder says nothing.
    region: usize,
    /// Outfits wearing it.
    wearers: BTreeSet<usize>,
    /// Outfit -> material of the mesh -> what is rendered.
    slots: HashMap<usize, IndexMap<u64, Slot>>,
}

#[derive(Debug, PartialEq)]
struct Group {
    name: String,
    region: usize,
    /// Indices of the pieces.
    members: Vec<usize>,
    blank: bool,
}

/// (pieces, always-worn pieces, bodygroups)
fn plan_groups(outfits: &[Outfit]) -> (Vec<Piece>, Vec<usize>, Vec<Group>) {
    let mut all: IndexMap<u64, Piece> = IndexMap::new();
    for (k, o) in outfits.iter().enumerate() {
        for part in &o.parts {
            let p = all.entry(part.prim).or_insert_with(|| Piece {
                prim: part.prim,
                label: part.label.clone(),
                region: slot_index(&part.template, &part.label),
                wearers: BTreeSet::new(),
                slots: HashMap::new(),
            });
            p.wearers.insert(k);
            p.slots.entry(k).or_insert_with(|| part.slots.clone());
        }
    }
    let pieces: Vec<Piece> = all.into_values().collect();
    let n = outfits.len();
    let (base, mut rest): (Vec<usize>, Vec<usize>) = (0..pieces.len()).partition(|i| pieces[*i].wearers.len() == n);
    let rank = |i: usize| {
        (
            !pieces[i].wearers.contains(&0),
            std::cmp::Reverse(pieces[i].wearers.len()),
        )
    };
    rest.sort_by_key(|i| (pieces[*i].region, rank(*i), pieces[*i].label.clone()));
    let mut groups: Vec<Group> = Vec::new();
    for i in rest {
        let p = &pieces[i];
        let apart = |m: &usize| pieces[*m].wearers.is_disjoint(&p.wearers);
        match groups
            .iter_mut()
            .find(|g| g.region == p.region && g.members.iter().all(apart))
        {
            Some(g) => g.members.push(i),
            None => groups.push(Group {
                name: SLOTS[p.region].1.into(),
                region: p.region,
                members: vec![i],
                blank: false,
            }),
        }
    }
    let mut seen: HashMap<String, usize> = HashMap::new();
    for g in &mut groups {
        let count = seen.entry(g.name.clone()).or_default();
        *count += 1;
        if *count > 1 {
            g.name = format!("{} {count}", g.name);
        }
        let worn: BTreeSet<usize> = g
            .members
            .iter()
            .flat_map(|m| pieces[*m].wearers.iter().copied())
            .collect();
        g.blank = worn.len() < n;
        // option 0 must be what the first variation wears (GMod starts every bodygroup at 0)
        g.members.sort_by_key(|m| rank(*m));
    }
    (pieces, base, groups)
}

/// Skin table of a model: one row per skin, material of the meshes -> material that replaces it.
type Skins = Vec<IndexMap<String, String>>;
/// (piece, material of its mesh)
type Column = (usize, u64);

/// Material of every column + skin table, with as few Source materials as possible: a slot that never changes uses its
/// variant directly (shared by every slot with that variant); slots that change the same way across skins share one
/// column material.
fn materials_for(columns: &[Column], rows: &[&IndexMap<Column, String>]) -> (IndexMap<Column, String>, Skins, usize) {
    let mut names = IndexMap::new();
    let mut shared: IndexMap<Vec<&String>, String> = IndexMap::new();
    for c in columns {
        let seq: Vec<&String> = rows.iter().map(|r| &r[c]).collect();
        let name = if seq.iter().all(|v| *v == seq[0]) {
            seq[0].clone()
        } else {
            let next = format!("c{:02}_{}", shared.len(), short(seq[0], 44));
            shared.entry(seq).or_insert(next).clone()
        };
        names.insert(*c, name);
    }
    let table: Skins = (0..rows.len())
        .map(|i| shared.iter().map(|(seq, col)| (col.clone(), seq[i].clone())).collect())
        .collect();
    let used: HashSet<&String> = names
        .values()
        .chain(table.iter().skip(1).flat_map(|r| r.values()))
        .collect();
    let count = used.len();
    (names, table, count)
}

pub struct Plan<'a> {
    source: &'a Glacier,
    cfg: &'a Config,
    name: String,
    outfits: Vec<Outfit>,
    fitted: Fitted,
    pieces: Vec<Piece>,
    base: Vec<usize>,
    groups: Vec<Group>,
    lod: u32,
    /// Meshes of every piece.
    posed: Vec<Vec<Part>>,
    /// Distinct materials.
    materials: usize,
    skins: Skins,
    /// Outfit -> skin.
    skin_of: Vec<usize>,
    addon: PathBuf,
    /// Folder of the materials, and name of the model.
    path: String,
    notes: Vec<String>,
    /// Source of the materials, for the page of the character.
    infos: Vec<Value>,
    old: OldMaterials,
}

/// The materials of the previous build. They stay until the new model compiled: a failed rebuild must not leave a
/// deployed playermodel without textures.
struct OldMaterials {
    dir: PathBuf,
    backup: PathBuf,
    done: bool,
}

impl OldMaterials {
    fn set_aside(dir: PathBuf) -> OldMaterials {
        let backup = files::with_suffix(&dir, ".old");
        // an older backup is the last good state: keep it, the folder is a partial run
        if dir.exists() && (backup.exists() || std::fs::rename(&dir, &backup).is_err()) {
            let _ = std::fs::remove_dir_all(&dir);
        }
        OldMaterials {
            dir,
            backup,
            done: false,
        }
    }
}

impl Drop for OldMaterials {
    /// Dropped once the new model exists, put back if it does not.
    fn drop(&mut self) {
        if !self.backup.exists() {
            return;
        }
        if self.done {
            let _ = std::fs::remove_dir_all(&self.backup);
        } else {
            let _ = std::fs::remove_dir_all(&self.dir);
            let _ = std::fs::rename(&self.backup, &self.dir);
        }
    }
}

impl Plan<'_> {
    /// Bodygroup values and skin of every variation of the game.
    fn presets(&self) -> Vec<Value> {
        let row = |(k, o): (usize, &Outfit)| {
            let mut bg = Map::new();
            for g in &self.groups {
                let worn = g.members.iter().position(|m| self.pieces[*m].wearers.contains(&k));
                bg.insert(g.name.clone(), worn.unwrap_or(g.members.len()).into());
                // "blank" is the last option
            }
            json!({"name": o.name, "variant": o.variant, "skin": self.skin_of[k], "bodygroups": bg})
        };
        self.outfits.iter().enumerate().map(row).collect()
    }

    /// Bodygroup option names; two meshes can come from parts with the same name (a mesh swapped by an outfit, the same
    /// garment in two body types): they are numbered.
    fn labels(&self, g: &Group) -> Vec<String> {
        let mut seen: HashMap<&str, usize> = HashMap::new();
        let mut out = Vec::new();
        for m in &g.members {
            let label = self.pieces[*m].label.as_str();
            let n = seen.entry(label).or_default();
            *n += 1;
            out.push(if *n == 1 {
                label.into()
            } else {
                format!("{label} ({n})")
            });
        }
        if g.blank {
            out.push("none".into());
        }
        out
    }

    fn meta(&self) -> Value {
        let groups: Vec<Value> = self
            .groups
            .iter()
            .map(|g| json!({"name": g.name, "options": self.labels(g)}))
            .collect();
        let base: Vec<&str> = self.base.iter().map(|i| self.pieces[*i].label.as_str()).collect();
        json!({
            "model": format!("models/{}.mdl", self.path),
            "family": self.outfits[0].family,
            "lod": self.lod,
            "groups": groups,
            "base": base,
            "skins": self.skins.len(),
            "presets": self.presets(),
            "materials": self.infos,
        })
    }

    fn compile(&mut self, title: &str, cancel: &Cancel, res: &mut CharacterResult) -> Result<()> {
        let parts = |i: &usize| self.posed[*i].iter();
        let base: Vec<&Part> = self.base.iter().flat_map(parts).collect();
        let mut shown = base.clone();
        for g in &self.groups {
            if self.pieces[g.members[0]].wearers.contains(&0) {
                shown.extend(parts(&g.members[0]));
            }
        }
        let groups = self.groups.iter().map(|g| BodyGroup {
            name: &g.name,
            options: g
                .members
                .iter()
                .map(|m| (self.pieces[*m].label.as_str(), parts(m).collect()))
                .collect(),
            blank: g.blank,
        });
        let mut skins = Vec::new();
        let varying: Vec<&String> = self.skins.first().map(|r| r.keys().collect()).unwrap_or_default();
        if self.skins.len() > 1 && !varying.is_empty() {
            // row 0 = the column materials of the SMDs (copies of the skin-0 variants); the other rows remap them
            let line = |names: Vec<&String>| {
                let names: Vec<String> = names.iter().map(|n| format!("\"{n}\"")).collect();
                format!("\t{{ {} }}", names.join(" "))
            };
            skins.extend([
                "$texturegroup \"skinfamilies\"".into(),
                "{".into(),
                line(varying.clone()),
            ]);
            skins.extend(
                self.skins[1..]
                    .iter()
                    .map(|r| line(varying.iter().map(|c| &r[*c]).collect())),
            );
            skins.push("}".into());
        }
        Job {
            cfg: self.cfg,
            addon: &self.addon,
            model: &self.path,
            cd: &self.path,
            fitted: &self.fitted,
            bodies: Bodies {
                base,
                groups: groups.collect(),
            },
            skins,
            shown,
            title: if title.is_empty() { &self.name } else { title },
            meta: Some(self.meta()),
            cancel,
        }
        .run(res)?;
        self.old.done = res.status == "OK";
        Ok(())
    }
}

/// Resolve the outfits, plan bodygroups/skins, convert every material variant, pose every mesh.
pub fn prepare<'a>(source: &'a Glacier, keys: &[String], opts: &CharacterOptions, cfg: &'a Config) -> Result<Plan<'a>> {
    let mut outfits = Vec::new();
    for k in keys {
        opts.cancel.check()?;
        outfits.push(source.outfits.resolve(source, unkey(k)?));
    }
    outfits.retain(|o| !o.parts.is_empty());
    if outfits.is_empty() {
        bail!("no outfit with visible parts");
    }
    let name = if opts.name.is_empty() {
        outfits[0].family.clone()
    } else {
        opts.name.clone()
    };
    let tpl = Template::load(cfg, Body::parse(&outfits[0].body))?;
    let (pieces, base, groups) = plan_groups(&outfits);
    let mut notes = Vec::new();

    // the heaviest variation must fit the triangle budget
    let prims: Vec<String> = pieces.iter().map(|p| key(p.prim)).collect();
    let heaviest = |tris: &[usize]| {
        let of = |k| {
            pieces
                .iter()
                .zip(tris)
                .filter(|(p, _)| p.wearers.contains(&k))
                .map(|(_, t)| t)
                .sum()
        };
        (0..outfits.len()).map(of).max().unwrap_or(0)
    };
    let (lod, mut models) = load_parts(source, &prims, opts, heaviest, &mut notes)?;
    // meshes without their own BORG are skinned to the rig the outfit declares
    for (p, (m, _)) in pieces.iter().zip(&mut models) {
        if m.rig.is_none() && m.submeshes.iter().any(|s| s.joints.is_some()) {
            let mut declared = p.wearers.iter().map(|k| outfits[*k].rig).filter(|r| *r != 0);
            m.rig = declared.find_map(|r| source.rig_of(r).ok());
        }
    }
    let rigs: Vec<_> = models.iter().filter_map(|m| m.0.rig.as_deref()).collect();
    let Some(fitted) = Fitted::new(tpl, &rigs)? else {
        bail!("no skinned part");
    };

    // materials: one Source material per (mesh, slot) column, one variant per skin
    let addon = cfg.addon_dir(source.id());
    let root = addon.join("materials");
    let path = model_path(cfg, source.id(), &name);
    let old = OldMaterials::set_aside(root.join(&path));
    let cache = TextureCache::new(source);
    let cd = cfg.ns(source.id());
    let mut converted: HashMap<String, (String, bool)> = HashMap::new(); // variant -> (material file, visible)
    let mut infos: IndexMap<String, Value> = IndexMap::new();
    let mut variant = |mati: u64, params: &Params| -> Result<(String, bool)> {
        let mat = source.load_material_variant(&key(mati), params)?;
        if let Some(c) = converted.get(&mat.key) {
            return Ok(c.clone());
        }
        opts.cancel.check()?;
        let r = materials::convert(&mat, &cache, &root, &cd, &opts.mat, &path)?;
        let seen = !r.drop && visible(&mat);
        if seen {
            let values = |v: &Vec<f64>| -> Vec<f64> { v.iter().map(|x| round_to(*x, 4)).collect() };
            let params: Map<String, Value> = mat
                .params
                .iter()
                .take(60)
                .map(|(k, v)| (k.clone(), json!(values(v))))
                .collect();
            let textures: Vec<Value> = mat
                .textures
                .iter()
                .map(|t| json!({"role": t.role, "slot": t.slot, "key": t.key}))
                .collect();
            let info = json!({"name": mat.name, "key": mat.key.chars().take(16).collect::<String>(),
                              "source_name": mat.source_name, "class": mat.family(), "params": params,
                              "textures": textures});
            infos.insert(mat.name.clone(), info);
        }
        converted.insert(mat.key.clone(), (mat.name.clone(), seen));
        Ok((mat.name, seen))
    };

    // per outfit: (mesh, slot) -> material variant
    let mut raw: Vec<IndexMap<Column, String>> = Vec::new();
    let mut columns: Vec<Column> = Vec::new();
    for k in 0..outfits.len() {
        let mut row = raw.first().cloned().unwrap_or_default();
        for (i, p) in pieces.iter().enumerate() {
            let wearer = p.wearers.get(&k).or(p.wearers.first()).copied().unwrap_or(0);
            for (mati, slot) in &p.slots[&wearer] {
                let (name, seen) = variant(slot.material, &slot.params)?;
                if seen && k == 0 {
                    columns.push((i, *mati));
                }
                row.insert((i, *mati), name);
            }
        }
        raw.push(row);
    }
    // identical colour sets collapse into one skin
    let mut sets: IndexSet<Vec<&String>> = IndexSet::new();
    let mut rows: Vec<&IndexMap<Column, String>> = Vec::new();
    let mut skin_of = Vec::new();
    for row in &raw {
        let (i, new) = sets.insert_full(columns.iter().map(|c| &row[c]).collect());
        if new {
            rows.push(row);
        }
        skin_of.push(i);
    }
    let mut kept = rows.len().min(MAX_SKINS);
    let (mut names, mut skins, mut count) = materials_for(&columns, &rows[..kept]);
    while count > MAX_MATERIALS && kept > 1 {
        kept -= 1;
        (names, skins, count) = materials_for(&columns, &rows[..kept]);
    }
    if kept < rows.len() {
        notes.push(format!(
            "{} colour sets, {kept} kept as skins (Source: {MAX_SKINS} skins, {MAX_MATERIALS} materials per model)",
            rows.len()
        ));
        skin_of.iter_mut().filter(|s| **s >= kept).for_each(|s| *s = 0);
    }
    for (col, v) in skins.iter().flatten() {
        // column materials = copies of the skin-0 variants
        let [src, dst] = [v, col].map(|n| old.dir.join(format!("{n}.vmt")));
        if src.exists() && !dst.exists() {
            std::fs::copy(src, dst)?;
        }
    }

    // meshes, posed and bound to the ValveBiped proportions skeleton
    let mut posed = Vec::new();
    for (i, (p, (model, mats))) in pieces.iter().zip(&models).enumerate() {
        let mut out = Vec::new();
        for sm in model.submeshes.iter().filter(|s| !character::is_layer(s, mats)) {
            let Some(name) = unkey(&sm.material_key).ok().and_then(|m| names.get(&(i, m))) else {
                continue;
            };
            let Some(rig) = model.rig.as_deref() else {
                // no skeleton found for this part: it cannot follow the body
                let note = format!("part {} skipped: no skeleton (BORG) found", p.label);
                if !notes.contains(&note) {
                    notes.push(note);
                }
                continue;
            };
            let mut part = fitted.skin(sm, Some(rig), name)?;
            part.key = name.clone();
            out.push(part);
        }
        posed.push(out);
    }
    Ok(Plan {
        source,
        cfg,
        name,
        outfits,
        fitted,
        pieces,
        base,
        groups,
        lod,
        posed,
        materials: count,
        skins,
        skin_of,
        addon,
        path,
        notes,
        infos: infos.into_values().collect(),
        old,
    })
}

/// The skeleton template follows the outfits' body type.
pub fn build(source: &Glacier, keys: &[String], opts: &CharacterOptions, cfg: &Config) -> Result<CharacterResult> {
    let name = if opts.name.is_empty() { "outfit" } else { &opts.name };
    character::told(name, |res| {
        let mut plan = prepare(source, keys, opts, cfg)?;
        res.name = plan.name.clone();
        res.lod = plan.lod;
        res.parts = plan.pieces.iter().map(|p| key(p.prim)).collect();
        res.materials = plan.materials;
        res.notes.append(&mut plan.notes);
        res.notes.push(format!(
            "{} bodygroups, {} skins, {} variations",
            plan.groups.len(),
            plan.skins.len(),
            plan.outfits.len()
        ));
        plan.compile(&opts.title, &opts.cancel, res)
    })
}

/// GLB with one node per bodygroup option and every skin material, plus the JSON the UI needs to switch
/// bodygroups/skins/presets.
pub fn export_preview(plan: &Plan, out: &Path, size: usize) -> Result<Value> {
    let mut scene = Preview::new(&plan.addon, &plan.path);
    let base = plan.base.iter().flat_map(|i| &plan.posed[*i]);
    base.enumerate().for_each(|(i, p)| scene.add("base", i, p));
    for (gi, g) in plan.groups.iter().enumerate() {
        for (oi, m) in g.members.iter().enumerate() {
            let tag = format!("g{gi}o{oi}");
            plan.posed[*m]
                .iter()
                .enumerate()
                .for_each(|(i, p)| scene.add(&tag, i, p));
        }
    }
    let shown: HashSet<&String> = plan.posed.iter().flatten().map(|p| &p.material).collect();
    let mut skins = Vec::new();
    for row in &plan.skins {
        let of = |(c, v): (&String, &String)| (c.clone(), scene.material(v).into());
        skins.push(Value::Object(
            row.iter().filter(|(c, _)| shown.contains(c)).map(of).collect(),
        ));
    }
    let mut meta = plan.meta();
    meta["skin_materials"] = skins.into();
    scene.save(out, size, &meta)?;
    log::debug!("{}: preview of {}", plan.source.id(), plan.name);
    Ok(meta)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::sources::glacier::outfit::Part as Worn;

    fn outfit(parts: &[(&str, u64)]) -> Outfit {
        let part = |(label, prim): &(&str, u64)| Worn {
            label: label.to_string(),
            prim: *prim,
            slots: IndexMap::new(),
            template: String::new(),
        };
        Outfit {
            parts: parts.iter().map(part).collect(),
            ..Default::default()
        }
    }

    #[test]
    fn meshes_worn_together_are_apart() {
        let all = [
            outfit(&[("head_a", 1), ("jacket_red", 2), ("hat_a", 5)]),
            outfit(&[("head_a", 1), ("jacket_blue", 3)]),
            outfit(&[("head_a", 1), ("jacket_blue", 3), ("jacket_over", 4)]),
        ];
        let (pieces, base, groups) = plan_groups(&all);
        assert_eq!(base.iter().map(|i| pieces[*i].prim).collect::<Vec<_>>(), [1]);
        let prims = |g: &Group| g.members.iter().map(|m| pieces[*m].prim).collect::<Vec<_>>();
        let hat = groups.iter().find(|g| prims(g) == [5]).unwrap();
        assert!(hat.blank);
        let jackets = groups.iter().find(|g| prims(g).contains(&2)).unwrap();
        assert_eq!((prims(jackets), jackets.blank), (vec![2, 3], false));
        let over = groups.iter().find(|g| prims(g) == [4]).unwrap();
        assert!(over.blank && over.name == format!("{} 2", jackets.name));
    }

    #[test]
    fn slots_that_change_together_share_a_material() {
        let cols = [(0, 1), (0, 2), (1, 1), (1, 2)];
        let row = |v: [&str; 4]| {
            cols.iter()
                .copied()
                .zip(v.map(String::from))
                .collect::<IndexMap<_, _>>()
        };
        let (a, b) = (
            row(["skin", "red", "red", "gold"]),
            row(["skin", "blue", "blue", "iron"]),
        );
        let (names, skins, count) = materials_for(&cols, &[&a, &b]);
        let names: Vec<&str> = names.values().map(String::as_str).collect();
        assert_eq!(names, ["skin", "c00_red", "c00_red", "c01_gold"]);
        assert_eq!(skins[1].values().collect::<Vec<_>>(), ["blue", "iron"]);
        assert_eq!(count, 5);
        let (_, skins, count) = materials_for(&cols, &[&a]);
        assert_eq!((skins, count), (vec![IndexMap::new()], 3));
    }
}
