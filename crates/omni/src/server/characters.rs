//! Characters workbench: outfit families and characters of a game, their preview and their player models.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::path::PathBuf;
use std::time::Instant;

use axum::extract::{Path, State};
use axum::http::HeaderMap;
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::jobs::{Request, Spec};
use super::props::{complete, texture_facts};
use super::{brief, off, send, told, Body, Fail, Reply, Shared, Q, S};
use crate::config::Config;
use crate::pipeline::{character_options, character_workers, material_options, Batch};
use crate::sources::{Character, Source};
use crate::targets::source::character::{build_character, preview_character, CharacterOptions};
use crate::{config, files, logs, settings};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/{sid}/characters", get(list))
        .route("/api/{sid}/characters/build-all", post(build_all))
        .route("/api/{sid}/characters/{key}/preview", post(preview))
        .route("/api/{sid}/characters/{key}/glb", get(glb))
        .route("/api/{sid}/characters/{key}/build", post(build))
}

#[derive(Deserialize)]
#[serde(default)]
struct Search {
    q: String,
    mission: String,
    role: String,
    body: String,
    kind: String,
    /// `yes` or `no`: only those that have a player model, or have none.
    built: String,
    limit: usize,
    offset: usize,
}
impl Default for Search {
    fn default() -> Self {
        let none = String::new;
        Search {
            q: none(),
            mission: none(),
            role: none(),
            body: none(),
            kind: none(),
            built: none(),
            limit: 400,
            offset: 0,
        }
    }
}

const FACETS: [&str; 4] = ["mission", "role", "body", "kind"];

fn field<'a>(c: &'a Character, name: &str) -> &'a str {
    match name {
        "mission" => &c.mission,
        "role" => &c.role,
        "body" => &c.body,
        _ => &c.kind,
    }
}

/// Characters whose player model is in the addon.
fn built(cfg: &Config, source: &dyn Source) -> HashSet<String> {
    let addon = cfg.addon_dir(source.id());
    let made = files::read_json(&addon.join("pm_registry.json")).unwrap_or_default();
    let there = made
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(path, _)| addon.join(path).is_file());
    let names: HashSet<&str> = there
        .filter_map(|(path, _)| path.rsplit('/').next()?.strip_suffix(".mdl"))
        .collect();
    let name = |c: &Character| crate::naming::slug(&source.character_name(c), 40);
    source
        .characters()
        .values()
        .filter(|c| names.contains(name(c).as_str()))
        .map(|c| c.id.clone())
        .collect()
}

async fn list(State(app): S, Path(sid): Path<String>, Q(s): Q<Search>) -> Reply<Json<Value>> {
    told(move || {
        let source = app.need(&sid, "characters")?;
        let all = source.characters();
        let done = built(&config::get(), &*source);
        let q = s.q.to_lowercase();
        let words: Vec<&str> = q.split_whitespace().collect();
        let wanted = [&s.mission, &s.role, &s.body, &s.kind];
        // `skip`: the facet being counted does not filter itself
        let keep = |c: &Character, skip: &str| {
            let text = [
                &c.id,
                &c.title,
                &c.mission,
                &c.role,
                c.variation.as_ref().unwrap_or(&c.id),
            ]
            .map(|t| t.to_lowercase());
            words.iter().all(|w| text.iter().any(|t| t.contains(w)))
                && FACETS
                    .iter()
                    .zip(wanted)
                    .all(|(f, v)| *f == skip || v.is_empty() || field(c, f) == v)
                && (s.built.is_empty() || done.contains(&c.id) == (s.built == "yes"))
        };
        let facet = |name: &str| {
            let mut n: BTreeMap<&str, usize> = BTreeMap::new();
            all.values()
                .filter(|c| keep(c, name))
                .for_each(|c| *n.entry(field(c, name)).or_default() += 1);
            let mut n: Vec<_> = n.into_iter().collect();
            n.sort_by_key(|(_, n)| std::cmp::Reverse(*n));
            json!(n
                .into_iter()
                .map(|(value, n)| json!({"value": value, "n": n}))
                .collect::<Vec<_>>())
        };
        let hits: Vec<&Character> = all.values().filter(|c| keep(c, "")).collect();
        let item = |c: &&Character| {
            let mut v = json!(c);
            if let Some(v) = v.as_object_mut() {
                v.shift_remove("variants");
                v.insert("count".into(), c.variants.len().into());
                v.insert("built".into(), done.contains(&c.id).into());
            }
            v
        };
        let items: Vec<Value> = hits.iter().skip(s.offset).take(s.limit.min(2000)).map(item).collect();
        let facets: serde_json::Map<String, Value> = FACETS.iter().map(|f| (f.to_string(), facet(f))).collect();
        Ok(json!({"total": hits.len(), "items": items, "facets": facets}))
    })
    .await
}

fn find(source: &dyn Source, id: &str) -> Reply<Character> {
    source
        .character(id)
        .ok_or_else(|| Fail::missing(format!("Personnage inconnu : {id}")))
}

// ---- preview -------------------------------------------------------------------------------------------------
/// A preview being prepared.
pub struct Building {
    since: Instant,
    stage: &'static str,
    error: Option<String>,
}

/// Previews prepared side by side, at most.
static TURN: parking_lot::Mutex<()> = parking_lot::Mutex::new(());

fn preview_files(sid: &str, id: &str) -> [PathBuf; 2] {
    let dir = config::get().previews().join(sid).join("characters");
    [dir.join(format!("{id}.glb")), dir.join(format!("{id}.json"))]
}

/// Bodygroups, skins, presets and materials of a character (and its GLB). Preparing a family converts its materials
/// (light, in a scratch addon) and poses its meshes, which takes seconds to a minute: the first call starts the work and
/// answers `{"status": "building"}`; the interface asks again until it is `ready`.
async fn preview(State(app): S, Path((sid, id)): Path<(String, String)>, Q(q): Q<Refresh>) -> Reply<Json<Value>> {
    told(move || {
        let source = app.need(&sid, "characters")?;
        let c = find(&*source, &id)?;
        let [glb, meta] = preview_files(&sid, &id);
        let name = format!("{sid}/{id}");
        let mut building = app.previews.lock();
        if let Some(b) = building.get(&name) {
            if let Some(why) = b.error.clone() {
                building.remove(&name);
                return Err(anyhow::anyhow!(why).into());
            }
            let elapsed = b.since.elapsed().as_secs();
            return Ok(json!({"status": "building", "elapsed": elapsed, "stage": b.stage}));
        }
        let ready = files::read_json(&meta).filter(|_| q.refresh == 0 && glb.is_file());
        let Some(mut data) = ready else {
            let stage = "en attente";
            let start = Building {
                since: Instant::now(),
                stage,
                error: None,
            };
            building.insert(name.clone(), start);
            let me = app.clone();
            std::thread::spawn(move || {
                let r = logs::guarded("aperçu", || {
                    let _one = TURN.lock();
                    if let Some(b) = me.previews.lock().get_mut(&name) {
                        b.stage = "matériaux, pose du squelette et aperçu 3D";
                    }
                    let opts = CharacterOptions {
                        mat: material_options("light", false), // the preview shows small textures
                        ..Default::default()
                    };
                    let mut cfg = (*config::get()).clone();
                    cfg.addon_override = Some(cfg.previews().join(source.id()).join("pm_addon"));
                    let size = settings::int("characters", "preview_size").max(64) as usize;
                    preview_character(&*source, &c, &opts, &cfg, &glb, size)
                });
                let mut building = me.previews.lock();
                match (r, building.get_mut(&name)) {
                    (Err(e), Some(b)) => b.error = Some(format!("{e:#}")),
                    _ => _ = building.remove(&name),
                }
            });
            return Ok(json!({"status": "building", "elapsed": 0, "stage": stage}));
        };
        drop(building);
        let model = data["model"].as_str().unwrap_or_default();
        let made = !model.is_empty() && config::get().addon_dir(&sid).join(model).is_file();
        data["status"] = "ready".into();
        data["built"] = made.into();
        data["variants"] = json!(c.variants);
        let textures = app.textures(&sid)?;
        for m in data["materials"].as_array_mut().into_iter().flatten() {
            for t in m["textures"].as_array_mut().into_iter().flatten() {
                let facts = texture_facts(textures.as_deref(), t["key"].as_str().unwrap_or_default());
                complete(t, facts);
            }
        }
        Ok(data)
    })
    .await
}

#[derive(Deserialize)]
struct Refresh {
    #[serde(default)]
    refresh: i64,
}

async fn glb(State(app): S, Path((sid, id)): Path<(String, String)>, headers: HeaderMap) -> Reply<Response> {
    let file = off(move || {
        find(&*app.need(&sid, "characters")?, &id)?;
        let [glb, _] = preview_files(&sid, &id);
        glb.is_file()
            .then_some(glb)
            .ok_or_else(|| Fail::missing("Aperçu pas encore construit"))
    })
    .await?;
    send(headers, file, "model/gltf-binary").await
}

// ---- player models -------------------------------------------------------------------------------------------
#[derive(Default, Deserialize)]
#[serde(default)]
struct Build {
    title: String,
    /// Variation numbers to include; the first one is the default look.
    variants: Option<Vec<i64>>,
    tex_quality: Option<String>,
    max_tris: Option<usize>,
}

/// The saved settings, with the texture quality of this request.
fn options(quality: Option<&String>) -> CharacterOptions {
    let mut st = settings::load();
    if let Some(q) = quality {
        st["textures"]["quality"] = json!(q);
    }
    character_options(&st, &Default::default())
}

async fn build(State(app): S, Path((sid, id)): Path<(String, String)>, Body(b): Body<Build>) -> Reply<Json<Value>> {
    told(move || {
        let source = app.need(&sid, "characters")?;
        let mut c = find(&*source, &id)?;
        let mut opts = options(b.tex_quality.as_ref());
        // the model keeps the name of the character, whatever its first variation
        opts.name = source.character_name(&c);
        opts.max_tris = b.max_tris.unwrap_or(opts.max_tris);
        opts.title = b.title.clone();
        if let Some(order) = b.variants.filter(|v| !v.is_empty()) {
            let all = std::mem::take(&mut c.variants);
            let missing: Vec<&i64> = order.iter().filter(|v| all.iter().all(|x| x.v != **v)).collect();
            if !missing.is_empty() {
                return Err(Fail::bad(format!("Variation(s) inconnue(s) : {missing:?}")));
            }
            c.variants = order
                .iter()
                .filter_map(|v| all.iter().find(|x| x.v == *v).cloned())
                .collect();
        }
        let title = if b.title.is_empty() { &c.title } else { &b.title };
        let me = app.clone();
        let id = app.jobs.start(Spec::new("character", title, &sid).total(1), move |h| {
            opts.cancel = h.cancel.clone();
            let r = build_character(&*source, &c, &opts, &config::get())?;
            me.forget_output(source.id());
            let mut row = json!(r);
            row["key"] = c.id.clone().into();
            h.result(&brief(&row));
            anyhow::ensure!(
                r.status == "OK",
                "{}",
                r.errors.first().map_or("échec de la construction", |e| e)
            );
            Ok(json!(r))
        })?;
        Ok(json!({"job": id}))
    })
    .await
}

/// Several player models; those already built are skipped unless asked.
#[derive(Clone, Deserialize, Serialize)]
#[serde(default)]
pub struct BuildAll {
    /// Every character when it is missing.
    ids: Option<Vec<String>>,
    skip_built: bool,
    tex_quality: Option<String>,
}
impl Default for BuildAll {
    fn default() -> Self {
        BuildAll {
            ids: None,
            skip_built: true,
            tex_quality: None,
        }
    }
}

pub fn start(app: &Shared, sid: &str, req: BuildAll) -> Reply {
    let source = app.need(sid, "characters")?;
    let all = source.characters();
    let mut ids: Vec<String> = match &req.ids {
        Some(ids) if !ids.is_empty() => ids.iter().filter(|i| all.contains_key(*i)).cloned().collect(),
        _ => all.keys().cloned().collect(),
    };
    if req.skip_built {
        let done = built(&config::get(), &*source);
        ids.retain(|i| !done.contains(i));
    }
    if ids.is_empty() {
        return Err(Fail::conflict("Tous les playermodels sont déjà construits"));
    }
    let request = BuildAll {
        ids: Some(ids.clone()),
        skip_built: false,
        ..req.clone()
    };
    let n = ids.len();
    let me = app.clone();
    let new = Spec::new("character", format!("{n} playermodel(s)"), sid)
        .total(n)
        .request(Request::new("characters", sid, request).listing("ids"));
    let id = app.jobs.start(new, move |h| {
        let cfg = config::get();
        let workers = character_workers(settings::int("props", "workers").max(0) as usize);
        let weight = |i: &String| (i.clone(), all.get(i).map_or(1, |c| c.variants.len().max(1)) as f64);
        h.plan(ids.iter().map(weight).collect::<HashMap<_, _>>(), workers.min(n));
        let batch = Batch {
            source: &*source,
            cfg: &cfg,
            workers,
            cancel: h.cancel.clone(),
            on_result: &|r| {
                if let Some(c) = r["key"].as_str().and_then(|k| all.get(k)) {
                    h.say(&format!("{} ({} variations)", c.title, c.variants.len()));
                }
                h.result(&brief(r));
            },
        };
        let done = batch.characters(&ids, &options(req.tex_quality.as_ref()));
        me.forget_output(source.id());
        let s = done?;
        Ok(json!({"built": s.ok, "failed": s.failed, "remaining": n - s.ok - s.failed}))
    })?;
    Ok(json!({"job": id}))
}

async fn build_all(State(app): S, Path(sid): Path<String>, Body(b): Body<BuildAll>) -> Reply<Json<Value>> {
    told(move || start(&app, &sid, b)).await
}
