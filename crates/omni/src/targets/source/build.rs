//! Build one source model into a GMod addon folder: materials -> SMD/QC -> studiomdl -> addon.

use std::collections::{BTreeSet, HashSet};
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{bail, Result};
use indexmap::IndexMap;
use serde::Serialize;
use serde_json::{json, Value};

use super::collision::{self, Method, Pieces};
use super::compile::compile;
use super::materials::{self, guess_surfaceprop, Options};
use super::smd;
use crate::catalog::Catalog;
use crate::config::Config;
use crate::ir::{Material, Model, SubMesh};
use crate::progress::{is_cancelled, Cancel};
use crate::sources::Source;
use crate::targets::image;
use crate::targets::shading::TextureCache;
use crate::{files, geom, logs, text};

/// Source units per metre.
pub const UNITS_PER_METER: f64 = 39.37;

/// surfaceprop -> (material density kg/m³, typical wall thickness m). Props are often hollow shells (fridge, cabinet):
/// mass = min(solid volume x density, surface x wall thickness x density).
const MATTER: [(&str, f64, f64); 14] = [
    ("metal", 7800.0, 0.0015),
    ("wood", 650.0, 0.02),
    ("glass", 2500.0, 0.004),
    ("concrete", 2300.0, 0.15),
    ("rock", 2600.0, 0.15),
    ("ceramic", 2300.0, 0.006),
    ("carpet", 150.0, 0.03),
    ("plastic", 1100.0, 0.003),
    ("cardboard", 700.0, 0.003),
    ("paper", 800.0, 0.01),
    ("rubber", 1100.0, 0.01),
    ("dirt", 1500.0, 0.1),
    ("foliage", 300.0, 0.002),
    ("default", 800.0, 0.01),
];
/// kg; GMod/VPhysics accepts up to 50000.
const MASS: (f64, f64) = (0.5, 50000.0);

fn matter(prop: &str) -> (f64, f64) {
    let m = MATTER.iter().find(|m| m.0 == prop).unwrap_or(&MATTER[13]);
    (m.1, m.2)
}

#[derive(Clone, Debug)]
pub struct BuildOptions {
    pub physics: bool,
    pub mat: Options,
    pub collision: Method,
    /// The game's own lower levels of detail become Source `$lod` models.
    pub lods: bool,
    pub cancel: Cancel,
}

impl Default for BuildOptions {
    fn default() -> Self {
        BuildOptions {
            physics: true,
            mat: Options::default(),
            collision: Method::Game,
            lods: true,
            cancel: Cancel::default(),
        }
    }
}

#[derive(Clone, Debug, Serialize)]
pub struct BuildResult {
    pub key: String,
    /// OK | PARTIAL | FAILED | SKIPPED (nothing to convert)
    pub status: &'static str,
    pub model: String,
    pub triangles: usize,
    pub materials: usize,
    pub seconds: IndexMap<&'static str, f64>,
    pub notes: Vec<String>,
    pub unknown_slots: Vec<String>,
    pub errors: Vec<String>,
}

impl BuildResult {
    pub fn failed(key: &str, why: String) -> BuildResult {
        BuildResult {
            key: key.into(),
            status: "FAILED",
            model: String::new(),
            triangles: 0,
            materials: 0,
            seconds: IndexMap::new(),
            notes: Vec::new(),
            unknown_slots: Vec::new(),
            errors: vec![why],
        }
    }

    fn time(&mut self, step: &'static str, since: Instant) {
        self.seconds
            .insert(step, text::round_to(since.elapsed().as_secs_f64(), 3));
    }
}

/// Path of the model a prop becomes, without `models/` nor extension.
pub fn model_path(cfg: &Config, source_id: &str, rel: &str, key: &str) -> String {
    let base = format!("{}/", cfg.ns(source_id));
    let path = format!("{base}{rel}");
    if path.chars().count() <= 110 {
        return path;
    }
    let leaf: String = rel.rsplit('/').next().unwrap_or(rel).chars().take(30).collect();
    format!("{base}{leaf}_{}", key[key.len().saturating_sub(6)..].to_lowercase())
}

/// The catalog row (`key`, `rel`, `cat`) a prop was converted from, given its model path inside the namespace
/// (`props/chair` for `models/<namespace>/<game>/props/chair.mdl`). Needs the catalog only, not the export.
pub fn prop_of_path(catalog: &Catalog, cfg: &Config, source_id: &str, inner: &str) -> Option<Value> {
    let read = |r: &rusqlite::Row| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?));
    let mut rows = catalog
        .query(
            "SELECT key, rel, cat FROM assets WHERE rel = ?",
            vec![inner.to_string().into()],
            read,
        )
        .ok()?;
    let tail = inner.rsplit('_').next().unwrap_or("");
    if rows.is_empty() && tail.len() == 6 {
        // a long path is shortened to <leaf>_<last 6 hex digits of the key>
        let like = format!("%{tail}");
        let sql = "SELECT key, rel, cat FROM assets WHERE lower(key) LIKE ?";
        rows = catalog.query(sql, vec![like.into()], read).ok()?;
    }
    let wanted = format!("{}/{inner}", cfg.ns(source_id));
    rows.into_iter()
        .find(|(key, rel, _)| model_path(cfg, source_id, rel, key) == wanted)
        .map(|(key, rel, cat)| json!({"key": key, "rel": rel, "cat": cat}))
}

/// Source `$lod` switch points (screen-size metric, already relative to the model's size): the game's LOD1/2/3.
const LOD_SWITCH: [u32; 3] = [12, 30, 60];
/// studiomdl limit, skin variants included.
const MAX_MATERIALS: usize = 128;
/// Triangles above which a studiomdl timeout is blamed on the mesh.
const BIG_MESH: usize = 50_000;

/// Seconds studiomdl may take: 60 s base, one more per 1,500 triangles, 10 minutes at most.
pub fn compile_timeout(triangles: usize) -> u64 {
    (60 + triangles as u64 / 1500).min(600)
}

/// Move a compiled file from the sandbox into the addon (same disk: a rename, no copy); copy if it cannot be moved
/// (other volume, file held by GMod...).
pub fn deploy_file(src: &Path, dst: &Path) -> std::io::Result<()> {
    if std::fs::rename(src, dst).is_err() {
        std::fs::copy(src, dst)?;
    }
    Ok(())
}

/// Files of a compiled model: `<stem>.mdl`, `<stem>.vvd`...
pub fn model_files(folder: &Path, stem: &str) -> Vec<PathBuf> {
    let start = format!("{stem}.");
    let mut all = files::children(folder);
    all.retain(|f| files::file_name(f).starts_with(&start));
    all
}

pub fn remove_model(folder: &Path, stem: &str) -> std::io::Result<()> {
    model_files(folder, stem).iter().try_for_each(|f| files::remove_file(f))
}

/// The state of one build: what the materials step learnt, used by the skins and the levels of detail.
struct Prop<'a> {
    source: &'a dyn Source,
    key: &'a str,
    opts: &'a BuildOptions,
    cache: TextureCache<'a>,
    materials_dir: PathBuf,
    cd: String,
    /// Material key -> material file.
    names: IndexMap<String, String>,
    dropped: HashSet<String>,
}

/// Overlay layers (game z-bias) get their own `$decal` variant of the material.
fn overlay_key(sm: &SubMesh) -> String {
    format!("{}|decal", sm.material_key)
}

impl Prop<'_> {
    /// Write the game's lower LODs as Source LOD models. A level is kept only when it really is lighter (< 75 % of the
    /// previous one's triangles); materials are those already converted for LOD0.
    fn lods(&self, model: &Model, work: &Path, scale: f32, res: &mut BuildResult) -> Result<Vec<String>> {
        let mut qc = Vec::new();
        let mut kept = 0;
        let mut prev = res.triangles;
        if model.lods.len() < 2 {
            return Ok(qc);
        }
        for lvl in model.lods.iter().copied().filter(|l| *l > model.lod) {
            let Some(switch) = LOD_SWITCH.get(kept) else {
                break;
            };
            // LODs are optional
            let Ok((mut lm, _)) = logs::guarded("LOD", || self.source.load_model(self.key, lvl)) else {
                continue;
            };
            if lm.lod != lvl {
                continue;
            }
            geom::dedupe_overlapping(&mut lm.submeshes);
            for sm in &mut lm.submeshes {
                if sm.zbias > 0 && self.names.contains_key(&overlay_key(sm)) {
                    sm.material_key = overlay_key(sm);
                }
            }
            let subs: Vec<&SubMesh> = lm
                .submeshes
                .iter()
                .filter(|s| !self.dropped.contains(&s.material_key) && self.names.contains_key(&s.material_key))
                .filter(|s| s.indices.len() >= 3)
                .collect();
            let tris: usize = subs.iter().map(|s| s.indices.len() / 3).sum();
            if subs.is_empty() || tris as f64 > 0.75 * prev as f64 {
                continue;
            }
            let file = format!("lod{lvl}.smd");
            smd::write_reference(&work.join(&file), &subs, &self.names, scale)?;
            qc.push(format!("$lod {switch}\n{{\n\treplacemodel \"ref.smd\" \"{file}\"\n}}"));
            res.notes.push(format!("LOD{lvl}: {tris} triangles"));
            kept += 1;
            prev = tris;
        }
        Ok(qc)
    }

    /// Colour/material variants the game's templates apply to this mesh -> `$texturegroup` (skin 0 = the mesh's own
    /// materials). Only materials that change in some variant are remapped.
    fn skins(&self, model: &Model, res: &mut BuildResult) -> Result<Vec<String>> {
        let variants = match logs::guarded("variants", || self.source.prop_variants(self.key)) {
            Ok(v) => v,
            Err(e) => {
                // variants are a bonus, never a failure
                res.notes.push(format!("variants skipped: {e}"));
                return Ok(Vec::new());
            }
        };
        let used: HashSet<&str> = model.submeshes.iter().map(|s| s.material_key.as_str()).collect();
        let mut rows: Vec<IndexMap<String, String>> = Vec::new();
        for var in &variants {
            let mut row = IndexMap::new();
            for (slot, (key, params)) in var {
                let Some(name) = self.names.get(slot) else {
                    continue;
                };
                if !used.contains(slot.as_str()) || self.dropped.contains(slot) {
                    continue;
                }
                let mat = self.source.load_material_variant(key, params)?;
                if mat.key == *slot {
                    continue;
                }
                let r = self.convert(&mat)?;
                if !r.drop {
                    row.insert(name.clone(), mat.name);
                }
            }
            if !row.is_empty() && !rows.contains(&row) {
                rows.push(row);
            }
        }
        let cols: BTreeSet<String> = rows.iter().flat_map(|r| r.keys().cloned()).collect();
        let count =
            |rows: &[IndexMap<String, String>]| rows.iter().flat_map(|r| r.values()).collect::<HashSet<_>>().len();
        while !rows.is_empty() && cols.len() + count(&rows) > MAX_MATERIALS {
            rows.pop();
        }
        if rows.is_empty() {
            return Ok(Vec::new());
        }
        let line = |f: &dyn Fn(&String) -> String| {
            let names: Vec<String> = cols.iter().map(|c| format!("\"{}\"", f(c))).collect();
            format!("\t{{ {} }}", names.join(" "))
        };
        let mut qc = vec![
            "$texturegroup \"skinfamilies\"".into(),
            "{".into(),
            line(&|c| c.clone()),
        ];
        qc.extend(rows.iter().map(|r| line(&|c| r.get(c).unwrap_or(c).clone())));
        qc.push("}".into());
        res.notes
            .push(format!("{} skins from the game's variants", rows.len() + 1));
        Ok(qc)
    }

    fn convert(&self, mat: &Material) -> Result<materials::MatResult> {
        self.opts.cancel.check()?;
        materials::convert(
            mat,
            &self.cache,
            &self.materials_dir,
            &self.cd,
            &self.opts.mat,
            &self.cd,
        )
    }
}

/// The surfaceprop that covers most of a model, and the mass of its shell (kg).
fn surface_and_shell(model: &Model, mats: &IndexMap<String, Material>) -> (&'static str, f64) {
    let mut by_prop: IndexMap<&'static str, f64> = IndexMap::new();
    let mut shell = 0.0;
    for sm in model.submeshes.iter().filter(|s| s.zbias <= 0) {
        let areas: Vec<f32> = sm
            .indices
            .chunks_exact(3)
            .map(|t| {
                let p = [0, 1, 2].map(|k| sm.positions[t[k] as usize]);
                let n = geom::cross(geom::sub(p[1], p[0]), geom::sub(p[2], p[0]));
                (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt()
            })
            .collect();
        let area = f64::from(image::sum(&areas) / 2.0);
        let (source, name) = mats
            .get(&sm.material_key)
            .map_or(("", ""), |m| (&m.source_name, &m.name));
        let prop = guess_surfaceprop(&[source, name]);
        *by_prop.entry(prop).or_default() += area;
        let (density, thickness) = matter(prop);
        shell += area * thickness * density;
    }
    // the first of the largest areas; "default" only when nothing is recognised
    let best = |named: bool| {
        by_prop
            .iter()
            .filter(|p| !named || *p.0 != "default")
            .fold(None, |b: Option<(&str, f64)>, (k, v)| match b {
                Some(b) if b.1 >= *v => Some(b),
                _ => Some((*k, *v)),
            })
    };
    let surf = best(true).or_else(|| best(false)).map_or("default", |b| b.0);
    let surf = if surf == "default" {
        guess_surfaceprop(&[&model.name])
    } else {
        surf
    };
    (surf, shell)
}

/// `$collisionmodel` block, and the physics mesh next to it. Empty when the object has no collision.
fn physics(
    source: &dyn Source,
    key: &str,
    model: &Model,
    opts: &BuildOptions,
    work: &Path,
    surf: &str,
    shell: f64,
    res: &mut BuildResult,
) -> Result<Vec<String>> {
    let mut p = Pieces::default();
    let mut method = String::new();
    if opts.collision == Method::Game {
        // the game's own shapes (dynamic variant first): what the object really collides with
        if let Some(game) = source.load_collision(key) {
            if collision::game_size(&game.shapes) > collision::MAX_PROP_SIZE {
                method = "scenery".into();
            } else {
                p = collision::from_game(&game.shapes);
                method = format!("game{}", if game.dynamic { " dynamic" } else { "" });
            }
        }
    }
    if p.hulls.is_empty() && method != "scenery" {
        let mut solids: Vec<&SubMesh> = model.submeshes.iter().filter(|s| s.zbias == 0).collect();
        if solids.is_empty() {
            solids = model.submeshes.iter().collect();
        }
        let how = if opts.collision == Method::Game {
            Method::Parts
        } else {
            opts.collision
        };
        p = collision::from_mesh(&solids, how);
        method = p.method.into();
    }
    if p.hulls.is_empty() {
        res.notes.push(
            if method == "scenery" {
                "no collision model (scenery-sized object)"
            } else {
                "no collision hull"
            }
            .into(),
        );
        return Ok(Vec::new());
    }
    let shell = if shell > 0.0 { shell } else { 1e9 };
    let mass = (p.solid * matter(surf).0).min(shell).clamp(MASS.0, MASS.1);
    smd::write_hulls(&work.join("phys.smd"), &p.hulls, UNITS_PER_METER as f32)?;
    let mut qc = vec![
        "$collisionmodel \"phys.smd\"".into(),
        "{".into(),
        format!("\t$mass {mass:.2}"),
    ];
    if p.hulls.len() > 1 {
        qc.push("\t$concave".into());
    }
    qc.push("}".into());
    res.notes.push(format!(
        "collision: {method} ({} piece(s)), {mass:.1} kg, {surf}",
        p.hulls.len()
    ));
    Ok(qc)
}

fn build(source: &dyn Source, key: &str, cfg: &Config, opts: &BuildOptions, res: &mut BuildResult) -> Result<()> {
    let t = Instant::now();
    let (mut model, mut mats) = source.load_model(key, 0)?;
    res.time("load", t);
    if model.submeshes.is_empty() {
        bail!("no geometry");
    }
    res.notes.append(&mut model.warnings);
    let dup = geom::dedupe_overlapping(&mut model.submeshes);
    if dup > 0 {
        res.notes
            .push(format!("{dup} duplicated coplanar triangle(s) removed (z-fighting)"));
        model.submeshes.retain(|s| s.indices.len() >= 3);
    }
    if model.skinned {
        res.notes
            .push("skinned model exported as a static pose (statue)".into());
    }
    let addon = cfg.addon_dir(source.id());
    for sm in &mut model.submeshes {
        if sm.zbias > 0 && mats.contains_key(&sm.material_key) {
            let key = overlay_key(sm);
            if !mats.contains_key(&key) {
                let mut m = mats[&sm.material_key].clone();
                m.key = key.clone();
                m.name += "_dcl";
                m.flags.insert("overlay".into());
                mats.insert(key.clone(), m);
            }
            sm.material_key = key;
        }
    }

    let t = Instant::now();
    let mut prop = Prop {
        source,
        key,
        opts,
        cache: TextureCache::new(source),
        materials_dir: addon.join("materials"),
        cd: cfg.ns(source.id()),
        names: IndexMap::new(),
        dropped: HashSet::new(),
    };
    let mut translucent = 0;
    for (k, mat) in &mats {
        let r = prop.convert(mat)?;
        prop.names.insert(k.clone(), mat.name.clone());
        if r.drop {
            prop.dropped.insert(k.clone());
        }
        translucent += usize::from(r.translucent);
        res.unknown_slots.extend(r.unknown_slots);
        res.notes.extend(r.notes.iter().map(|n| format!("{}: {n}", mat.name)));
    }
    if !prop.dropped.is_empty() {
        model.submeshes.retain(|s| !prop.dropped.contains(&s.material_key));
        res.notes.push(format!(
            "{} decal material(s) without usable alpha removed",
            prop.dropped.len()
        ));
        if model.submeshes.is_empty() {
            res.status = "SKIPPED";
            res.notes.push("only decal layers (nothing to draw)".into());
            return Ok(());
        }
    }
    res.materials = mats.len();
    res.time("materials", t);

    let t = Instant::now();
    let mpath = model_path(cfg, source.id(), &model.name, key);
    let work = cfg.sandbox().join("modelsrc").join(&mpath);
    let subs: Vec<&SubMesh> = model.submeshes.iter().collect();
    let scale = UNITS_PER_METER as f32;
    res.triangles = smd::write_reference(&work.join("ref.smd"), &subs, &prop.names, scale)?;
    let lods = if opts.lods {
        prop.lods(&model, &work, scale, res)?
    } else {
        Vec::new()
    };
    let (surf, shell) = surface_and_shell(&model, &mats);

    let mut qc = vec![
        format!("$modelname \"{mpath}.mdl\""),
        "$staticprop".into(),
        format!("$surfaceprop \"{surf}\""),
        "$body \"body\" \"ref.smd\"".into(),
        format!("$cdmaterials \"{}/\"", prop.cd),
        "$sequence \"idle\" \"ref.smd\" loop fps 1".into(),
    ];
    qc.extend(lods);
    if translucent > 0 && translucent < mats.len() {
        qc.push("$mostlyopaque".into()); // opaque parts drawn in the opaque pass, glass sorted after
    }
    qc.extend(prop.skins(&model, res)?);
    let phys = if opts.physics {
        physics(source, key, &model, opts, &work, surf, shell, res)?
    } else {
        Vec::new()
    };
    let qc_file = work.join("model.qc");
    let write = |parts: &[&[String]]| files::write(&qc_file, parts.concat().join("\n") + "\n");
    write(&[&qc, &phys])?;
    res.time("write", t);

    let t = Instant::now();
    let (folder, stem) = mpath.rsplit_once('/').unwrap_or(("", &mpath));
    let outdir = cfg.sandbox().join("models").join(folder);
    let dest = addon.join("models").join(folder);
    remove_model(&outdir, stem)?; // nothing left from an earlier run can be copied by mistake
    let timeout = compile_timeout(res.triangles);
    let mut cr = compile(&qc_file, cfg, timeout, &opts.cancel)?;
    // the physics compiler hangs or fails on some degenerate/huge hulls: keep the model, drop its collision. A timeout
    // on a big mesh is the mesh itself, not the hulls: retrying without them would only cost it twice.
    if !cr.ok && !phys.is_empty() && !(cr.timed_out && res.triangles > BIG_MESH) {
        write(&[&qc])?;
        let why: String = cr.errors.first().map_or("?", String::as_str).chars().take(80).collect();
        res.notes
            .push(format!("collision removed: studiomdl could not build it ({why})"));
        remove_model(&outdir, stem)?;
        cr = compile(&qc_file, cfg, timeout, &opts.cancel)?;
    }
    res.time("compile", t);
    if !cr.ok {
        res.errors.extend(cr.errors.iter().take(8).cloned());
        if res.errors.is_empty() {
            let n = cr.log.chars().count();
            res.errors.push(cr.log.chars().skip(n.saturating_sub(400)).collect());
        }
        return Ok(());
    }

    std::fs::create_dir_all(&dest)?;
    remove_model(&dest, stem)?; // a .phy of an earlier build must not outlive its model
    let built = model_files(&outdir, stem);
    if built.is_empty() {
        bail!("compiler produced no files");
    }
    for f in built {
        deploy_file(&f, &dest.join(files::file_name(&f)))?;
    }
    let _ = std::fs::remove_dir_all(&work); // SMD sources (MBs each) are only kept when a build fails
    res.model = format!("models/{mpath}.mdl");
    res.status = if res.unknown_slots.is_empty() && cr.warnings.is_empty() {
        "OK"
    } else {
        "PARTIAL"
    };
    res.notes.extend(cr.warnings.into_iter().take(5));
    Ok(())
}

/// One prop. Every failure is told in the result; only a cancellation is an error.
pub fn build_model(source: &dyn Source, key: &str, cfg: &Config, opts: &BuildOptions) -> Result<BuildResult> {
    let t = Instant::now();
    let mut res = BuildResult::failed(key, String::new());
    res.errors.clear();
    if let Err(e) = logs::guarded("conversion", || build(source, key, cfg, opts, &mut res)) {
        if is_cancelled(&e) {
            return Err(e);
        }
        log::warn!(target: "omni.build", "{key} failed: {e:#}");
        res.status = "FAILED";
        res.errors.push(format!("{e:#}"));
    }
    res.time("total", t);
    Ok(res)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn long_paths_are_shortened_and_found_back() {
        let d = tempfile::tempdir().unwrap();
        let cfg = Config::at(d.path());
        let rel = format!("props/{}/a_chair_with_a_very_long_name_indeed", "x".repeat(100));
        let row = |key: &str, rel: &str| crate::catalog::Asset {
            key: key.into(),
            name: rel.into(),
            rel: rel.into(),
            size: 1,
            cat: "props".into(),
            skinned: 0,
            linked: 0,
        };
        let short = model_path(&cfg, "007fl", &rel, "00ABCDEF12345678");
        assert_eq!(short, "omni/007fl/a_chair_with_a_very_long_name__345678");
        let c = Catalog::open(&d.path().join("c.sqlite")).unwrap();
        c.build(false, || {
            Ok(vec![
                row("00ABCDEF12345678", &rel),
                row("0000000000000001", "props/chair"),
            ])
        })
        .unwrap();
        let find = |inner: &str| prop_of_path(&c, &cfg, "007fl", inner).map(|r| r["key"].clone());
        assert_eq!(find(&short["omni/007fl/".len()..]), Some("00ABCDEF12345678".into()));
        assert_eq!(find("props/chair"), Some("0000000000000001".into()));
        assert_eq!(find("props/table"), None);
    }

    #[test]
    fn timeouts_grow_with_the_mesh() {
        assert_eq!([0, 1500, 10_000_000].map(compile_timeout), [60, 61, 600]);
    }
}
