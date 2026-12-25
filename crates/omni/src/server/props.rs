//! Props workbench: the meshes of a game, what the inspector shows about one before its conversion, and conversions.
//!
//! Props, characters and converted models answer the same shape of details (figures, materials with the game's own
//! textures, collision, output), so the interface shows one inspector for all.

use std::collections::BTreeMap;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use indexmap::IndexMap;
use omni_formats::aloc::Shape;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::jobs::{Handle, Request, Spec};
use super::{brief, off, send, told, Body, Fail, Reply, Shared, Q, S};
use crate::catalog::{Asset, Filter};
use crate::ir::Material;
use crate::pipeline::{clamp_workers, prop_options, read_report, Batch, Stats};
use crate::sources::{Source, Variant};
use crate::targets::source::build::model_path;
use crate::texcatalog::TextureCatalog;
use crate::text::round_to;
use crate::{config, files, pipeline, preview, settings};

/// Textures of a glTF export, at most.
const GLTF_SIZE: usize = 4096;
/// Props a filter can start at once.
const MOST: i64 = 200_000;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/{sid}/props", get(list))
        .route("/api/{sid}/props/categories", get(categories))
        .route("/api/{sid}/props/keys", get(keys))
        .route("/api/{sid}/props/convert", post(convert))
        .route("/api/{sid}/props/{key}/glb", get(glb))
        .route("/api/{sid}/props/{key}/details", get(details))
        .route("/api/{sid}/models/gltf", post(gltf))
}

async fn categories(State(app): S, Path(sid): Path<String>) -> Reply<Json<Vec<Value>>> {
    told(move || {
        app.need(&sid, "props")?;
        Ok(app.catalog(&sid)?.categories()?)
    })
    .await
}

fn yes() -> i64 {
    1
}
fn hundred() -> i64 {
    100
}

/// What the list of props shows.
#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
    #[serde(default)]
    cat: String,
    /// all | no | only
    #[serde(default)]
    statues: String,
    #[serde(default = "yes")]
    named: i64,
    /// `yes` or `no`: only what is converted, or is not.
    #[serde(default)]
    done: String,
    #[serde(default = "hundred")]
    limit: i64,
    #[serde(default)]
    offset: i64,
}

impl Search {
    fn filter(&self) -> Filter {
        Filter {
            q: self.q.clone(),
            cat: self.cat.clone(),
            skinned: match self.statues.as_str() {
                "no" => Some(false),
                "only" => Some(true),
                _ => None,
            },
            named_only: self.named != 0,
        }
    }
}

/// The rows of a search and their number; `converted` tells whether a row is in the addon.
fn rows(app: &Shared, sid: &str, s: &Search, limit: i64) -> Reply<(i64, Vec<(Asset, bool)>)> {
    app.need(sid, "props")?;
    let (cat, conv, cfg) = (app.catalog(sid)?, app.converted(sid), config::get());
    let there = |a: Asset| {
        let done = conv.contains(&model_path(&cfg, sid, &a.rel, &a.key));
        (a, done)
    };
    if s.done.is_empty() {
        let found = cat.search(&s.filter(), limit, s.offset)?;
        return Ok((cat.total(&s.filter())?, found.into_iter().map(there).collect()));
    }
    // the addon is not in the catalog: filtered in memory
    let mut all: Vec<_> = cat.search(&s.filter(), -1, 0)?.into_iter().map(there).collect();
    all.retain(|(_, done)| *done == (s.done == "yes"));
    let total = all.len() as i64;
    Ok((
        total,
        all.into_iter()
            .skip(s.offset.max(0) as usize)
            .take(limit.max(0) as usize)
            .collect(),
    ))
}

async fn list(State(app): S, Path(sid): Path<String>, Q(s): Q<Search>) -> Reply<Json<Value>> {
    told(move || {
        let (total, found) = rows(&app, &sid, &s, s.limit.clamp(0, 500))?;
        let item = |(a, done): &(Asset, bool)| {
            json!({"key": a.key, "rel": a.rel, "size": a.size, "cat": a.cat, "skinned": a.skinned, "linked": a.linked,
                   "converted": done})
        };
        Ok(json!({"total": total, "items": found.iter().map(item).collect::<Vec<_>>()}))
    })
    .await
}

/// Keys of every prop the list shows.
async fn keys(State(app): S, Path(sid): Path<String>, Q(mut s): Q<Search>) -> Reply<Json<Vec<String>>> {
    told(move || {
        s.offset = 0;
        let found = rows(&app, &sid, &s, 50_000)?.1;
        Ok(found.into_iter().map(|(a, _)| a.key).collect())
    })
    .await
}

// ---- one prop ------------------------------------------------------------------------------------------------
/// Keys are 16 hexadecimal digits: nothing else ever reaches a file name.
pub fn checked(key: &str) -> Reply<String> {
    let ok = key.len() == 16 && key.bytes().all(|b| b.is_ascii_hexdigit());
    ok.then(|| key.to_uppercase()).ok_or_else(|| Fail::bad("Clé invalide"))
}

async fn glb(State(app): S, Path((sid, key)): Path<(String, String)>, headers: HeaderMap) -> Reply<Response> {
    let file = off(move || {
        let (source, key) = (app.need(&sid, "props")?, checked(&key)?);
        let file = config::get()
            .previews()
            .join(&sid)
            .join("props")
            .join(format!("{key}.glb"));
        if !file.is_file() {
            let (model, mats) = source
                .load_model(&key, 0)
                .map_err(|e| Fail::missing(format!("{e:#}")))?;
            preview::model(
                &*source,
                &model,
                &mats,
                &file,
                settings::int("viewer", "texture_size").max(64) as usize,
            )?;
        }
        Ok(file)
    })
    .await?;
    send(headers, file, "model/gltf-binary").await
}

/// What the catalog knows of a texture, without decoding it.
pub fn texture_facts(catalog: Option<&TextureCatalog>, key: &str) -> Value {
    match catalog.and_then(|c| c.get(key).ok().flatten()) {
        Some(r) => json!({"width": r["width"], "height": r["height"], "format": r["fmt"], "found": true,
                          "name": r["name"], "bytes": r["bytes"]}),
        None => json!({"found": false}),
    }
}

/// Add the fields of `more` that `to` does not have.
pub fn complete(to: &mut Value, more: Value) {
    if let (Some(to), Value::Object(more)) = (to.as_object_mut(), more) {
        for (k, v) in more {
            to.entry(k).or_insert(v);
        }
    }
}

fn material(m: &Material, catalog: Option<&TextureCatalog>) -> Value {
    let class = m
        .flags
        .iter()
        .find_map(|f| f.strip_prefix("class:"))
        .unwrap_or_default();
    let mut flags: Vec<&str> = m
        .flags
        .iter()
        .map(String::as_str)
        .filter(|f| !f.starts_with("class:"))
        .collect();
    flags.sort_unstable();
    let texture = |t: &crate::ir::TextureRef| {
        let mut v = json!({"role": t.role, "slot": t.slot, "key": t.key});
        complete(&mut v, texture_facts(catalog, &t.key));
        v
    };
    let params: BTreeMap<&str, Vec<f64>> = m
        .params
        .iter()
        .take(80)
        .map(|(k, v)| (k.as_ref(), v.iter().map(|x| round_to(*x, 4)).collect()))
        .collect();
    json!({"key": m.key, "name": m.name, "source_name": m.source_name, "class": class, "flags": flags,
           "params": params, "textures": m.textures.iter().map(texture).collect::<Vec<_>>(),
           "unknown_slots": m.unknown_slots})
}

/// The game's own collision, as counted by the inspector.
fn collision(source: &dyn Source, key: &str) -> Value {
    let Some(c) = source.load_collision(key) else {
        return Value::Null;
    };
    let mut kinds: IndexMap<&str, usize> = IndexMap::new();
    for s in &c.shapes.shapes {
        let kind = match s {
            Shape::Convex { .. } => "convex",
            Shape::Mesh { .. } => "mesh",
            Shape::Box { .. } => "box",
            Shape::Sphere { .. } => "sphere",
            Shape::Capsule { .. } => "capsule",
        };
        *kinds.entry(kind).or_default() += 1;
    }
    json!({"resource": c.resource, "dynamic": c.dynamic, "shapes": kinds})
}

/// Everything the inspector shows about a mesh of the game, before its conversion.
async fn details(State(app): S, Path((sid, key)): Path<(String, String)>) -> Reply<Json<Value>> {
    told(move || {
        let (source, key) = (app.need(&sid, "props")?, checked(&key)?);
        let (model, mats) = source.load_model(&key, 0).map_err(|e| Fail::missing(format!("{e:#}")))?;
        let textures = app.textures(&sid)?;
        let row = app.catalog(&sid)?.get(&key);
        let points = || model.submeshes.iter().flat_map(|s| &s.positions);
        let extent = points().next().map(|first| {
            let grow = |(lo, hi): ([f32; 3], [f32; 3]), p: &[f32; 3]| {
                ([0, 1, 2].map(|i| lo[i].min(p[i])), [0, 1, 2].map(|i| hi[i].max(p[i])))
            };
            let (lo, hi) = points().fold((*first, *first), grow);
            [0, 1, 2].map(|i| round_to(f64::from(hi[i] - lo[i]), 4))
        });
        let variant = |(i, v): (usize, &Variant)| {
            json!({"index": i, "slots": v.len(), "params": v.values().map(|x| x.1.len()).sum::<usize>()})
        };
        let variants = source.prop_variants(&key).unwrap_or_default();
        let c = config::get();
        let path = row.as_ref().map(|r| format!("models/{}.mdl", model_path(&c, &sid, &r.rel, &key)));
        let made = path.as_ref().map(|p| c.addon_dir(&sid).join(p)).filter(|f| f.is_file());
        let shown = row.as_ref();
        Ok(json!({
            "key": key,
            "rel": shown.map_or(&model.name, |r| &r.rel),
            "cat": shown.map_or("", |r| &r.cat),
            "name": shown.map_or("", |r| &r.name),
            "size": shown.map_or(0, |r| r.size),
            "kind": "prop",
            "skinned": model.skinned,
            "lod": model.lod,
            "lods": model.lods,
            "submeshes": model.submeshes.len(),
            "triangles": model.submeshes.iter().map(|s| s.indices.len() / 3).sum::<usize>(),
            "vertices": model.submeshes.iter().map(|s| s.positions.len()).sum::<usize>(),
            "extent": extent,
            "bones": model.rig.as_ref().map_or(0, |r| r.names.len()),
            "warnings": model.warnings.iter().take(20).collect::<Vec<_>>(),
            "materials": mats.values().map(|m| material(m, textures.as_deref())).collect::<Vec<_>>(),
            "variants": variants.iter().enumerate().take(64).map(variant).collect::<Vec<_>>(),
            "collision": collision(&*source, &key),
            "output": {"path": path.unwrap_or_default(), "converted": made.is_some(),
                       "mtime": made.map_or(0.0, |f| files::mtime(&f).map_or(0.0, files::seconds))},
        }))
    })
    .await
}

// ---- conversions ---------------------------------------------------------------------------------------------
/// The filter of the list: convert everything that matches without sending 50,000 keys.
#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
struct Matching {
    q: String,
    cat: String,
    skinned: Option<i64>,
    named_only: bool,
}
impl Default for Matching {
    fn default() -> Self {
        Matching {
            q: String::new(),
            cat: String::new(),
            skinned: None,
            named_only: true,
        }
    }
}

/// What to convert, and the settings that differ from the saved ones.
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Convert {
    keys: Vec<String>,
    /// Used when `keys` is empty.
    #[serde(skip_serializing)]
    filter: Option<Matching>,
    physics: Option<bool>,
    lods: Option<bool>,
    collision: Option<String>,
    tex_quality: Option<String>,
    lossless_normals: Option<bool>,
    gltf: Option<bool>,
    workers: Option<usize>,
}

impl Convert {
    /// The props asked for: a job run again converts exactly the same.
    fn resolve(&mut self, app: &Shared, sid: &str) -> Reply<()> {
        if let (true, Some(f)) = (self.keys.is_empty(), self.filter.take()) {
            let filter = Filter {
                q: f.q,
                cat: f.cat,
                skinned: f.skinned.map(|s| s != 0),
                named_only: f.named_only,
            };
            self.keys = app.catalog(sid)?.keys(&filter, MOST)?;
        }
        if self.keys.is_empty() {
            return Err(Fail::bad("Aucun modèle choisi"));
        }
        Ok(())
    }
}

/// Write the .glb of models as a step of a job; returns what was written, and logs what failed.
fn write_gltf(h: &Handle, source: &dyn Source, keys: &[String], workers: usize, whole: bool) -> anyhow::Result<Stats> {
    let total = keys.len() as u64;
    h.step("Export glTF (.glb)", total);
    let done = std::sync::atomic::AtomicU64::new(0);
    let cfg = config::get();
    let batch = Batch {
        source,
        cfg: &cfg,
        workers,
        cancel: h.cancel.clone(),
        on_result: &|_| {
            let n = done.fetch_add(1, std::sync::atomic::Ordering::Relaxed) + 1;
            h.step_count(n, total);
            if whole {
                h.count(n, total);
            }
        },
    };
    let stats = batch.gltf(keys, GLTF_SIZE)?;
    for r in read_report(&stats.report)
        .iter()
        .filter(|r| r["status"] == "FAILED")
        .take(50)
    {
        let text = |v: &Value| v.as_str().unwrap_or_default().to_string();
        h.say(&format!("glTF {} : {}", text(&r["key"]), text(&r["errors"][0])));
    }
    Ok(stats)
}

/// Queue a conversion; one heavy job runs at a time.
pub fn start(app: &Shared, sid: &str, mut req: Convert) -> Reply {
    let source = app.need(sid, "props")?;
    req.resolve(app, sid)?;
    let mut st = settings::load();
    let changes = [
        ("props", "physics", json!(req.physics)),
        ("props", "lods", json!(req.lods)),
        ("props", "collision", json!(req.collision)),
        ("textures", "quality", json!(req.tex_quality)),
        ("textures", "lossless_normals", json!(req.lossless_normals)),
    ];
    for (section, key, value) in changes {
        if !value.is_null() {
            st[section][key] = value;
        }
    }
    let workers = clamp_workers(
        req.workers
            .unwrap_or_else(|| st["props"]["workers"].as_u64().unwrap_or(0) as usize),
    );
    let gltf = req.gltf.unwrap_or(st["props"]["gltf"] == true);
    let n = req.keys.len();
    let request = Request::new("props", sid, &req).listing("keys");
    let (me, game, keys) = (app.clone(), sid.to_string(), req.keys);
    let id = app.jobs.start(
        Spec::new("props", format!("{n} prop(s)"), sid)
            .total(n)
            .request(request),
        move |h| {
            h.steps(1 + u32::from(gltf));
            h.step("Conversion pour GMod", 0);
            let cfg = config::get();
            let batch = Batch {
                source: &*source,
                cfg: &cfg,
                workers,
                cancel: h.cancel.clone(),
                on_result: &|r| h.result(&brief(r)),
            };
            let done = batch.props(&keys, &prop_options(&st, &h.cancel), None, &|sizes, n| h.plan(sizes, n));
            me.forget_output(&game);
            let mut out = json!(done?);
            if gltf && !h.cancel.is_set() {
                out["gltf"] = write_gltf(h, &*source, &keys, workers, false)?.ok.into();
                out["gltf_folder"] = json!(cfg.gltf_dir(&game));
            }
            Ok(out)
        },
    )?;
    Ok(json!({"job": id}))
}

async fn convert(State(app): S, Path(sid): Path<String>, Body(b): Body<Convert>) -> Reply<Json<Value>> {
    told(move || start(&app, &sid, b)).await
}

/// Models to glTF only, without the conversion for Garry's Mod.
async fn gltf(State(app): S, Path(sid): Path<String>, Body(mut b): Body<Convert>) -> Reply<Json<Value>> {
    told(move || {
        let source = app.need(&sid, "props")?;
        b.resolve(&app, &sid)?;
        let n = b.keys.len();
        let new = Spec::new("maintenance", format!("glTF : {n} modèle(s)"), &sid).total(n);
        let id = app.jobs.start(new, move |h| {
            h.steps(1);
            let workers =
                pipeline::clamp_workers(b.workers.unwrap_or(settings::int("props", "workers").max(0) as usize));
            let s = write_gltf(h, &*source, &b.keys, workers, true)?;
            Ok(json!({"écrits": s.ok, "échecs": s.failed, "dossier": config::get().gltf_dir(source.id())}))
        })?;
        Ok(json!({"job": id}))
    })
    .await
}
