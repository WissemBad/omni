//! One GMod player model from the skinned parts of a character: what every game shares (meshes on ValveBiped, compile,
//! registration, preview), and the builder of the games whose characters are plain meshes. The outfits of 007 First
//! Light have their own planner (see `outfit`).

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::Instant;

use anyhow::{anyhow, bail, Result};
use indexmap::IndexMap;
use rayon::prelude::*;
use serde::Serialize;
use serde_json::{json, Map, Value};

use super::build::{deploy_file, model_files, remove_model};
use super::compile::compile;
use super::materials::{self, Options};
use super::outfit;
use super::playermodel::{Body, Fitted, Part, Template, UNITS_PER_METER};
use crate::config::Config;
use crate::ir::{Material, SubMesh};
use crate::naming::slug;
use crate::preview::{self, Look, Node};
use crate::progress::{is_cancelled, Cancel};
use crate::sources::{Character, Source};
use crate::targets::image::Rgba;
use crate::targets::shading::TextureCache;
use crate::text::{self, rx};
use crate::{files, logs};

/// Seconds studiomdl may take for a character.
const TIMEOUT: u64 = 300;
/// The lowest level of detail a heavy character is reduced to.
const LAST_LOD: u32 = 4;

#[derive(Clone, Debug)]
pub struct CharacterOptions {
    /// Name of the model file; empty = the character's own.
    pub name: String,
    pub title: String,
    /// Of characters whose game does not say it.
    pub body: Body,
    /// Default level of detail of each part.
    pub lod: u32,
    /// If the character is heavier, a lower level is chosen automatically.
    pub max_tris: usize,
    pub mat: Options,
    pub cancel: Cancel,
}

impl Default for CharacterOptions {
    fn default() -> Self {
        CharacterOptions {
            name: String::new(),
            title: String::new(),
            body: Body::Male,
            lod: 2,
            max_tris: 60_000,
            mat: Options::default(),
            cancel: Cancel::default(),
        }
    }
}

#[derive(Clone, Debug, Default, Serialize)]
pub struct CharacterResult {
    pub name: String,
    /// OK | FAILED
    pub status: String,
    pub model: String,
    pub triangles: usize,
    pub lod: u32,
    pub parts: Vec<String>,
    pub materials: usize,
    pub seconds: f64,
    pub notes: Vec<String>,
    pub errors: Vec<String>,
}

impl CharacterResult {
    pub fn new(name: &str) -> CharacterResult {
        CharacterResult {
            name: name.into(),
            status: "FAILED".into(),
            ..Default::default()
        }
    }
}

/// Path of the player models inside the namespace of a game.
pub fn model_path(cfg: &Config, source_id: &str, name: &str) -> String {
    format!("{}/pm/{}", cfg.ns(source_id), slug(name, 40))
}

/// A material with no texture that can be seen is a simulation/collision proxy (cloth pockets, linings...).
pub fn visible(mat: &Material) -> bool {
    let seen = ["base", "normal", "srm", "spec", "emissive", "orm"];
    mat.textures.iter().any(|t| seen.contains(&t.role.as_str()))
}

/// Dirt/decal layers make no sense on a player model.
pub fn is_layer(sm: &SubMesh, mats: &IndexMap<String, Material>) -> bool {
    let decal = |m: &Material| m.source_name.to_lowercase().contains("decal");
    sm.zbias > 0 && mats.get(&sm.material_key).is_some_and(decal)
}

// ---- compile -------------------------------------------------------------------------------------------------
/// Meshes of a character: the part always visible, and the options of its bodygroups.
pub struct Bodies<'a> {
    pub base: Vec<&'a Part>,
    pub groups: Vec<BodyGroup<'a>>,
}

pub struct BodyGroup<'a> {
    pub name: &'a str,
    /// (label, meshes)
    pub options: Vec<(&'a str, Vec<&'a Part>)>,
    pub blank: bool,
}

pub struct Job<'a> {
    pub cfg: &'a Config,
    pub addon: &'a Path,
    /// `<namespace>/pm/<name>`
    pub model: &'a str,
    /// Folder of its materials.
    pub cd: &'a str,
    pub fitted: &'a Fitted,
    pub bodies: Bodies<'a>,
    /// `$texturegroup` block.
    pub skins: Vec<String>,
    /// What is visible when the model spawns: measures the hitboxes and the ragdoll.
    pub shown: Vec<&'a Part>,
    pub title: &'a str,
    /// Written next to the model.
    pub meta: Option<Value>,
    pub cancel: &'a Cancel,
}

impl Job<'_> {
    /// Write the meshes and the QC, compile them and put the model in the addon; the result says what happened.
    pub fn run(&self, res: &mut CharacterResult) -> Result<()> {
        res.triangles = self.shown.iter().map(|p| p.triangles()).sum();
        if self.shown.is_empty() {
            res.errors.push("no visible geometry".into());
            return Ok(());
        }
        let work = self.cfg.sandbox().join("modelsrc").join(self.model);
        let _ = std::fs::remove_dir_all(&work);
        std::fs::create_dir_all(&work)?;
        let mut bodies = Vec::new();
        if !self.bodies.base.is_empty() {
            self.fitted.write_reference(&work.join("base.smd"), &self.bodies.base)?;
            bodies.push("$body \"body\" \"base.smd\"".to_string());
        }
        for (gi, g) in self.bodies.groups.iter().enumerate() {
            bodies.extend([format!("$bodygroup \"{}\"", g.name), "{".into()]);
            for (oi, (label, parts)) in g.options.iter().enumerate() {
                self.cancel.check()?;
                let file = format!("g{gi:02}_{oi:02}_{}.smd", outfit::short(label, 40));
                self.fitted.write_reference(&work.join(&file), parts)?;
                bodies.push(format!("\tstudio \"{file}\""));
            }
            if g.blank {
                bodies.push("\tblank".into());
            }
            bodies.push("}".into());
        }
        let f = self.fitted;
        f.tpl.write_skeleton(&work.join("reference_male.smd"), &f.tpl.world)?; // stock reference pose
        f.tpl.write_skeleton(&work.join("proportions.smd"), &f.shape)?; // same bones, character proportions
        f.write_physics(&work.join("phys.smd"), &self.shown)?;
        let qc = work.join("model.qc");
        files::write(&qc, f.qc(self.model, self.cd, &bodies, &self.skins, &self.shown)?)?;

        let (folder, stem) = self.model.rsplit_once('/').unwrap_or(("", self.model));
        let outdir = self.cfg.sandbox().join("models").join(folder);
        let dest = self.addon.join("models").join(folder);
        remove_model(&outdir, stem)?; // nothing from an earlier compile can be copied by mistake
        let cr = compile(&qc, self.cfg, TIMEOUT, self.cancel)?;
        if !cr.ok {
            res.errors.extend(cr.errors.into_iter().take(8));
            if res.errors.is_empty() {
                let n = cr.log.chars().count();
                res.errors.push(cr.log.chars().skip(n.saturating_sub(600)).collect());
            }
            return Ok(());
        }
        let built = model_files(&outdir, stem);
        if built.is_empty() {
            bail!("compiler produced no files");
        }
        std::fs::create_dir_all(&dest)?;
        remove_model(&dest, stem)?;
        for file in built {
            deploy_file(&file, &dest.join(files::file_name(&file)))?;
        }
        let _ = std::fs::remove_dir_all(&work); // SMD sources are only kept when a build fails
        if let Some(meta) = &self.meta {
            files::write_json(&dest.join(format!("{stem}.json")), meta)?;
        }
        res.model = format!("models/{}.mdl", self.model);
        res.status = "OK".into();
        res.notes.extend(cr.warnings.into_iter().take(5));
        register(self.addon, self.title, &res.model)
    }
}

/// Keep a registry of converted player models and (re)generate the Lua that exposes them in GMod.
pub fn register(addon: &Path, title: &str, model: &str) -> Result<()> {
    let reg = addon.join("pm_registry.json");
    std::fs::create_dir_all(addon)?;
    let _lock = files::FileLock::hold(&addon.join("pm_registry.lock")); // characters built at the same time
    let mut items = match files::read_json(&reg) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    };
    items.insert(model.into(), title.into());
    files::write_json(&reg, &items)?;
    write_lua(addon, &items)
}

/// A Lua string: UTF-8 as is, only the quote, the backslash and control characters are escaped.
fn lua_text(s: &str) -> String {
    let mut o = String::from("\"");
    for c in s.chars() {
        match c {
            '"' | '\\' => o.extend(['\\', c]),
            c if c.is_control() => o.push(' '),
            c => o.push(c),
        }
    }
    o + "\""
}

pub fn write_lua(addon: &Path, items: &Map<String, Value>) -> Result<()> {
    let mut rows: Vec<(&String, &str)> = items.iter().map(|(m, t)| (m, t.as_str().unwrap_or(""))).collect();
    rows.sort();
    let mut out = String::from("-- generated by omni: registers the converted player models\nlocal models = {\n");
    for (model, title) in rows {
        out += &format!("\t{{ name = {}, model = {} }},\n", lua_text(title), lua_text(model));
    }
    out += "}\nfor _, m in ipairs(models) do\n\tplayer_manager.AddValidModel(m.name, m.model)\n\
            \tplayer_manager.AddValidHands(m.name, \"models/weapons/c_arms_citizen.mdl\", 0, \"00000000\")\n\
            \tlist.Set(\"PlayerOptionsModel\", m.name, m.model)\nend\n";
    Ok(files::write(
        &addon.join("lua").join("autorun").join("omni_playermodels.lua"),
        out,
    )?)
}

// ---- preview -------------------------------------------------------------------------------------------------
rx!(rx_base, r#""\$basetexture"\s+"([^"]+)""#);
rx!(rx_bump, r#""\$bumpmap"\s+"([^"]+)""#);

/// Image of a texture written by omni.
pub fn read_vtf(path: &Path, size: usize) -> Result<Rgba> {
    let (w, h, px) = omni_formats::vtf::decode_vtf(&std::fs::read(path)?, size).map_err(anyhow::Error::msg)?;
    Ok(Rgba { w, h, px })
}

/// How a material file of an addon looks (its textures are read back from the export: what GMod will show).
pub fn vmt_look(materials: &Path, cd: &str, name: &str) -> Look {
    let read = std::fs::read(materials.join(cd).join(format!("{name}.vmt"))).unwrap_or_default();
    let text = String::from_utf8_lossy(&read);
    let texture = |r: &regex::Regex| {
        let file = materials.join(format!("{}.vtf", &r.captures(&text)?[1]));
        file.is_file().then_some(file)
    };
    Look {
        name: name.into(),
        base: texture(rx_base()),
        normal: texture(rx_bump()),
        alpha: if text.contains("$alphatest") {
            "MASK"
        } else if text.contains("$translucent") {
            "BLEND"
        } else {
            "OPAQUE"
        },
    }
}

/// The scene the viewer shows: one mesh per part, named `<tag>|<material>|<number>`.
pub struct Preview {
    materials: PathBuf,
    cd: String,
    looks: IndexMap<String, Look>,
    pub nodes: Vec<Node>,
}

impl Preview {
    pub fn new(addon: &Path, cd: &str) -> Preview {
        Preview {
            materials: addon.join("materials"),
            cd: cd.into(),
            looks: IndexMap::new(),
            nodes: Vec::new(),
        }
    }

    /// Index of a material file in the scene.
    pub fn material(&mut self, name: &str) -> usize {
        if let Some(i) = self.looks.get_index_of(name) {
            return i;
        }
        let look = vmt_look(&self.materials, &self.cd, name);
        self.looks.insert_full(name.into(), look).0
    }

    pub fn add(&mut self, tag: &str, i: usize, p: &Part) {
        let material = Some(self.material(&p.material));
        self.nodes.push(Node {
            name: format!("{tag}|{}|{i}", p.key),
            positions: p.positions.iter().map(|x| (x / UNITS_PER_METER) as f32).collect(),
            normals: p.normals.iter().map(|x| *x as f32).collect(),
            uvs: p.uvs.as_flattened().to_vec(),
            indices: p.indices.clone(),
            material,
            skin: None,
        });
    }

    /// Write the GLB, and next to it what the page shows about the character.
    pub fn save(self, out: &Path, size: usize, meta: &Value) -> Result<()> {
        let looks: Vec<Look> = self.looks.into_values().collect();
        preview::scene(&self.nodes, &looks, out, size, &read_vtf, None)?;
        Ok(files::write_json(&out.with_extension("json"), meta)?)
    }
}

// ---- characters made of plain meshes -------------------------------------------------------------------------
struct Prepared {
    fitted: Fitted,
    parts: Vec<Part>,
    /// Material of the source -> material file and what it was made from.
    materials: IndexMap<String, Material>,
    addon: PathBuf,
    cd: String,
}

/// Load the meshes at the requested level of detail, or a lower one until they fit the triangle budget. `heaviest` tells
/// the triangles shown at once from those of every mesh.
pub fn load_parts(
    source: &dyn Source,
    keys: &[String],
    opts: &CharacterOptions,
    heaviest: impl Fn(&[usize]) -> usize,
    notes: &mut Vec<String>,
) -> Result<(u32, Vec<(crate::ir::Model, IndexMap<String, Material>)>)> {
    let mut lod = opts.lod;
    let loaded = loop {
        opts.cancel.check()?;
        let loaded = keys
            .par_iter()
            .map(|k| source.load_model(k, lod))
            .collect::<Result<Vec<_>>>()?;
        let tris: Vec<usize> = loaded.iter().map(|m| m.0.triangles()).collect();
        if heaviest(&tris) <= opts.max_tris || lod >= LAST_LOD {
            break loaded;
        }
        lod += 1;
    };
    if lod != opts.lod {
        notes.push(format!("LOD raised to {lod} to fit {} triangles", opts.max_tris));
    }
    Ok((lod, loaded))
}

/// Pose the skeleton of the parts onto ValveBiped and convert their materials into the addon.
fn prepare(
    source: &dyn Source,
    keys: &[String],
    opts: &CharacterOptions,
    cfg: &Config,
    res: &mut CharacterResult,
) -> Result<Prepared> {
    let tpl = Template::load(cfg, opts.body)?;
    res.parts = keys.to_vec();
    let (lod, loaded) = load_parts(source, keys, opts, |t| t.iter().sum(), &mut res.notes)?;
    res.lod = lod;
    let rigs: Vec<_> = loaded.iter().filter_map(|m| m.0.rig.as_deref()).collect();
    let fitted = Fitted::new(tpl, &rigs)?.ok_or_else(|| anyhow!("no skinned part (no skeleton)"))?;

    // skin and cloth are plain VertexLitGeneric: same converter as props
    let mut mats: IndexMap<String, Material> = IndexMap::new();
    for (_, m) in &loaded {
        mats.extend(m.iter().map(|(k, m)| (k.clone(), m.clone())));
    }
    let (addon, cd) = (cfg.addon_dir(source.id()), cfg.ns(source.id()));
    let cache = TextureCache::new(source);
    let mut dropped = HashSet::new();
    for (k, mat) in &mats {
        opts.cancel.check()?;
        let r = materials::convert(mat, &cache, &addon.join("materials"), &cd, &opts.mat, &cd)?;
        if r.drop || !visible(mat) {
            dropped.insert(k.as_str());
        }
    }
    let mut parts = Vec::new();
    let mut some = false;
    for (model, own) in &loaded {
        for sm in model.submeshes.iter().filter(|s| !is_layer(s, own)) {
            some = true;
            if !dropped.contains(sm.material_key.as_str()) {
                let name = mats.get(&sm.material_key).map_or("default", |m| &m.name);
                parts.push(fitted.skin(sm, model.rig.as_deref(), name)?);
            }
        }
        if model.rig.is_none() {
            res.notes
                .push(format!("{}: rigid part, attached to the pelvis", model.name));
        }
    }
    if !some {
        bail!("no geometry");
    }
    res.materials = mats.len();
    Ok(Prepared {
        fitted,
        parts,
        materials: mats,
        addon,
        cd,
    })
}

/// Every failure is told in the result; only a cancellation is an error.
pub fn told(name: &str, build: impl FnOnce(&mut CharacterResult) -> Result<()>) -> Result<CharacterResult> {
    let t = Instant::now();
    let mut res = CharacterResult::new(name);
    if let Err(e) = logs::guarded("character", || build(&mut res)) {
        if is_cancelled(&e) {
            return Err(e);
        }
        log::warn!(target: "omni.character", "{name} failed: {e:#}");
        res.status = "FAILED".into();
        res.errors.push(format!("{e:#}"));
    }
    res.seconds = text::round_to(t.elapsed().as_secs_f64(), 2);
    Ok(res)
}

/// One model from skinned meshes that share a skeleton.
pub fn build_parts(
    source: &dyn Source,
    keys: &[String],
    opts: &CharacterOptions,
    cfg: &Config,
) -> Result<CharacterResult> {
    told(&opts.name, |res| {
        let p = prepare(source, keys, opts, cfg, res)?;
        let shown: Vec<&Part> = p.parts.iter().collect();
        Job {
            cfg,
            addon: &p.addon,
            model: &model_path(cfg, source.id(), &opts.name),
            cd: &p.cd,
            fitted: &p.fitted,
            bodies: Bodies {
                base: shown.clone(),
                groups: Vec::new(),
            },
            skins: Vec::new(),
            shown,
            title: if opts.title.is_empty() { &opts.name } else { &opts.title },
            meta: None,
            cancel: &opts.cancel,
        }
        .run(res)
    })
}

fn preview_parts(
    source: &dyn Source,
    keys: &[String],
    opts: &CharacterOptions,
    cfg: &Config,
    out: &Path,
    size: usize,
) -> Result<Value> {
    let p = prepare(source, keys, opts, cfg, &mut CharacterResult::new(&opts.name))?;
    let mut scene = Preview::new(&p.addon, &p.cd);
    for (i, part) in p.parts.iter().enumerate() {
        scene.add("base", i, part);
    }
    let textures = |m: &Material| -> Vec<Value> {
        m.textures
            .iter()
            .map(|t| json!({"role": t.role, "slot": t.slot, "key": t.key}))
            .collect()
    };
    let materials: Vec<Value> = p
        .materials
        .iter()
        .map(|(k, m)| json!({"name": m.name, "key": k, "source": m.source_name, "textures": textures(m)}))
        .collect();
    let meta = json!({
        "model": format!("models/{}.mdl", model_path(cfg, source.id(), &opts.name)),
        "family": opts.name,
        "lod": 0,
        "groups": [],
        "base": [opts.name],
        "skins": 1,
        "presets": [{"name": opts.name, "variant": 0, "skin": 0, "bodygroups": {}}],
        "materials": materials,
        "skin_materials": [{}],
    });
    scene.save(out, size, &meta)?;
    Ok(meta)
}

// ---- any character -------------------------------------------------------------------------------------------
/// Options of a character of the list: its name, its body and its title unless they are given.
fn options_of(source: &dyn Source, c: &Character, opts: &CharacterOptions) -> CharacterOptions {
    let mut o = opts.clone();
    if o.name.is_empty() {
        o.name = source.character_name(c);
    }
    if source.outfits().is_none() {
        o.lod = 0;
        o.name = slug(&o.name, 40);
        o.body = Body::parse(&c.body);
        if o.title.is_empty() {
            o.title = c.title.clone();
        }
    }
    o
}

fn keys_of(c: &Character) -> Vec<String> {
    c.variants.iter().map(|v| v.key.clone()).collect()
}

/// Build a character of the game's list; the first variant is the one the model spawns with.
pub fn build_character(
    source: &dyn Source,
    c: &Character,
    opts: &CharacterOptions,
    cfg: &Config,
) -> Result<CharacterResult> {
    let o = options_of(source, c, opts);
    match source.outfits() {
        Some(game) => outfit::build(game, &keys_of(c), &o, cfg),
        None => build_parts(source, &keys_of(c), &o, cfg),
    }
}

/// GLB of a character as it will be exported (its materials go to the addon of `cfg`, a scratch one), and the metadata
/// its page shows.
pub fn preview_character(
    source: &dyn Source,
    c: &Character,
    opts: &CharacterOptions,
    cfg: &Config,
    out: &Path,
    size: usize,
) -> Result<Value> {
    let o = options_of(source, c, opts);
    match source.outfits() {
        Some(game) => outfit::export_preview(&outfit::prepare(game, &keys_of(c), &o, cfg)?, out, size),
        None => preview_parts(source, &keys_of(c), &o, cfg, out, size),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn models_are_registered_in_order() {
        let d = tempfile::tempdir().unwrap();
        register(d.path(), "Éva \"X\"", "models/b.mdl").unwrap();
        register(d.path(), "Bond", "models/a.mdl").unwrap();
        register(d.path(), "Eva", "models/b.mdl").unwrap();
        let reg = files::read_json(&d.path().join("pm_registry.json")).unwrap();
        assert_eq!(reg, json!({"models/b.mdl": "Eva", "models/a.mdl": "Bond"}));
        let lua = std::fs::read_to_string(d.path().join("lua/autorun/omni_playermodels.lua")).unwrap();
        assert!(lua.contains("\t{ name = \"Bond\", model = \"models/a.mdl\" },\n\t{ name = \"Eva\""));
        assert_eq!(lua_text("Éva \"X\"\n"), "\"Éva \\\"X\\\" \"");
    }
}
