//! What does not belong to a workbench: state of omni, home page of a game, settings, folders, jobs, updates.

use std::convert::Infallible;
use std::path::{Path as FsPath, PathBuf};
use std::time::{Duration, Instant};

use axum::extract::{Path, State};
use axum::http::header;
use axum::response::sse::{Event, KeepAlive, Sse};
use axum::response::{IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::jobs::Spec;
use super::{flag, library, off, picked, told, Body, Fail, Page, Reply, Shared, Q, S};
use crate::targets::source::{deploy, gmod};
use crate::{config, files, games, logs, monitor, reset, settings, setup, sources, update, windows, VERSION};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/system", get(|State(a): S| told(move || Ok(system(&a)))))
        .route("/api/sources", get(|| told(|| Ok(list_sources()))))
        .route(
            "/api/onboarding",
            get(|| told(|| Ok(json!({"needed": settings::first_run()})))),
        )
        .route("/api/monitor", get(|| told(|| Ok(monitor::sample()))))
        .route("/api/diagnostic", get(|State(a): S| told(move || Ok(diagnostic(&a)))))
        .route(
            "/api/focus",
            post(|State(a): S, Q(q): Q<Focus>| async move { focus(&a, &q.path) }),
        )
        .route(
            "/api/shutdown",
            post(|State(a): S, Q(q): Q<Shutdown>| told(move || shutdown(&a, q.force))),
        )
        .route(
            "/api/reveal",
            post(|Body(b): Body<Reveal>| told(move || reveal(&b.target))),
        )
        // settings
        .route(
            "/api/settings",
            get(|| told(|| Ok(all_settings(settings::load())))).put(save_settings),
        )
        .route("/api/settings/reset", post(|| told(reset_settings)))
        .route("/api/reset/data", get(preview_reset).post(start_reset))
        .route("/api/home", get(|| told(|| Ok(home()))))
        .route(
            "/api/home/pick",
            post(|| told(|| picked(windows::pick_folder("Dossier Omni")))),
        )
        .route(
            "/api/home/move",
            post(|Body(b): Body<Move>| told(move || move_home(b.path.trim()))),
        )
        .route("/api/home/cancel", post(|| told(cancel_move)))
        // updates
        .route("/api/update", get(|| told(|| Ok(update::check(false)))))
        .route("/api/update/check", post(|| told(|| Ok(update::check(true)))))
        .route(
            "/api/update/install",
            post(|State(a): S| told(move || install_update(&a))),
        )
        // jobs
        .route(
            "/api/jobs",
            get(|State(a): S, Q(p): Q<Page>| told(move || Ok(a.jobs.recent(p.limit.min(200), p.offset)))),
        )
        .route("/api/jobs/stream", get(|State(a): S| async move { stream(a) }))
        .route(
            "/api/jobs/clear",
            post(|State(a): S| told(move || Ok(a.jobs.clear_finished()))),
        )
        .route(
            "/api/jobs/{job}",
            get(job).delete(|State(a): S, Path(id): Path<String>| told(move || a.jobs.remove(&id))),
        )
        .route("/api/jobs/{job}/results", get(results))
        .route("/api/jobs/{job}/report", get(report))
        .route(
            "/api/jobs/{job}/cancel",
            post(|State(a): S, Path(id): Path<String>| told(move || a.jobs.cancel(&id))),
        )
        .route(
            "/api/jobs/{job}/front",
            post(|State(a): S, Path(id): Path<String>| told(move || a.jobs.move_to_front(&id))),
        )
        .route("/api/jobs/{job}/retry", post(retry))
        // a game
        .route(
            "/api/{sid}/info",
            get(|State(a): S, Path(sid): Path<String>| told(move || info(&a, &sid))),
        )
        .route(
            "/api/{sid}/overview",
            get(|State(a): S, Path(sid): Path<String>| told(move || overview(&a, &sid))),
        )
        .route(
            "/api/{sid}/storage",
            get(|State(a): S, Path(sid): Path<String>| told(move || storage(&a, &sid))),
        )
        .route("/api/{sid}/deploy", post(link))
        .route(
            "/api/{sid}/gma",
            post(|State(a): S, Path(sid): Path<String>| told(move || pack(&a, &sid))),
        )
        .route(
            "/api/{sid}/previews/clear",
            post(|State(a): S, Path(sid): Path<String>| told(move || clear(&a, &sid))),
        )
        .route(
            "/api/{sid}/catalog/rebuild",
            post(|State(a): S, Path(sid): Path<String>| told(move || rebuild(&a, &sid))),
        )
        .route("/api/gmod/status", get(|| told(|| Ok(gmod_status()))))
        .route("/api/{sid}/gmod/launch", post(launch))
        // pictures of the viewer
        .route(
            "/api/screenshots",
            post(save_shot).layer(axum::extract::DefaultBodyLimit::max(MAX_SHOT)),
        )
        .route(
            "/api/screenshots/reveal",
            post(|Q(q): Q<Shot>| told(move || reveal_shot(&q.path))),
        )
        .route(
            "/api/screenshots/copy",
            post(|Q(q): Q<Shot>| told(move || copy_shot(&q.path))),
        )
}

// ---- omni ----------------------------------------------------------------------------------------------------
fn system(app: &Shared) -> Value {
    let c = config::get();
    let gmad = c.gmod.join("bin").join("gmad.exe");
    let web = app.web.as_deref().map(|p| p.display().to_string());
    let ready = setup::status();
    let tool =
        |key: &str, label: &str, ok: bool, path: String| json!({"key": key, "label": label, "ok": ok, "path": path});
    json!({
        "version": VERSION, "workspace": c.workspace, "exports": c.exports(), "home": c.home(),
        "namespace": c.namespace, "cpus": settings::cpus(),
        "setup": {"ready": ready["ready"], "can_convert": ready["can_convert"]},
        "tools": [
            tool("studiomdl", "StudioMDL (compilation des modèles)", c.studiomdl.is_file(), c.studiomdl.display().to_string()),
            tool("gmod", "Garry’s Mod", c.gmod.join("garrysmod").is_dir(), c.gmod.display().to_string()),
            tool("gmad", "gmad (paquets .gma)", gmad.is_file(), gmad.display().to_string()),
            tool("web", "Interface construite", web.is_some(), web.unwrap_or_default()),
        ],
    })
}

fn list_sources() -> Vec<Value> {
    let c = config::get();
    let one = |sid: String| {
        let mut d = sources::describe(&sid)
            .inspect_err(|e| log::warn!("source {sid}: {e:#}"))
            .ok()?;
        d["deployed"] = deploy::link_path(&c, &sid).exists().into();
        d["ready"] = games::status(&sid)["ready"].clone();
        Some(d)
    };
    sources::ids().into_iter().filter_map(one).collect()
}

/// Everything a bug report needs: versions, paths, setup, the end of the log.
fn diagnostic(app: &Shared) -> Value {
    let c = config::get();
    let st = setup::status();
    let mut lines = vec![
        format!("omni {VERSION} ({} {})", std::env::consts::OS, std::env::consts::ARCH),
        format!("workspace: {}", c.workspace.display()),
        format!("assets: {}", c.assets_sorted().display()),
        format!("gmod: {}", c.gmod.display()),
        format!("studiomdl: {}", c.studiomdl.display()),
        format!("setup: ready={} can_convert={}", st["ready"], st["can_convert"]),
    ];
    for j in app.jobs.recent(10, 0) {
        let text = |k: &str| j[k].as_str().unwrap_or_default().chars().take(120).collect::<String>();
        lines.push(format!(
            "job {} {} {} {}",
            text("id"),
            text("kind"),
            text("phase"),
            text("error")
        ));
    }
    json!({"text": format!("{}\n\n--- log ---\n{}", lines.join("\n"), logs::tail(200))})
}

#[derive(Deserialize)]
struct Focus {
    #[serde(default)]
    path: String,
}

/// A second launch asks the open window to come to the front, on the viewer when it opens a file.
fn focus(app: &Shared, page: &str) -> Json<Value> {
    let window = app.window.get();
    if let Some(w) = window {
        w.show(if page.starts_with("/view") { page } else { "" });
    }
    Json(json!({"ok": window.is_some()}))
}

#[derive(Deserialize)]
struct Shutdown {
    #[serde(default, deserialize_with = "flag")]
    force: bool,
}

/// Running jobs are cut short: asked for confirmation first.
fn shutdown(app: &Shared, force: bool) -> Reply {
    let live = app.jobs.live("", "");
    if let (Some(first), false) = (live.first(), force) {
        let label = first["label"].as_str().unwrap_or_default();
        return Err(Fail::conflict(format!(
            "{} travail(aux) en cours ou en attente : {label}",
            live.len()
        )));
    }
    app.jobs.shutdown();
    later(app, 500);
    Ok(json!({"ok": true}))
}

/// Quit once the answer has been sent.
fn later(app: &Shared, ms: u64) {
    let app = app.clone();
    std::thread::spawn(move || {
        std::thread::sleep(Duration::from_millis(ms));
        app.quit();
    });
}

#[derive(Deserialize)]
struct Reveal {
    target: String,
}

fn reveal(target: &str) -> Reply {
    let c = config::get();
    let folder = match target {
        "home" => c.home(),
        "exports" => c.exports(),
        "workspace" => c.workspace.clone(),
        _ => return Err(Fail::bad("Dossier inconnu")),
    };
    std::fs::create_dir_all(&folder)?;
    windows::reveal(&folder)?;
    Ok(json!({"ok": true}))
}

// ---- settings ------------------------------------------------------------------------------------------------
fn all_settings(values: Value) -> Value {
    json!({"values": values, "defaults": settings::defaults()})
}

async fn save_settings(Body(mut patch): Body<Value>) -> Reply<Json<Value>> {
    told(move || {
        if let Some(paths) = patch["paths"].as_object_mut() {
            // checked like the setup page does, on what changes only: a saved folder that has since vanished does not
            // block the rest
            let current = &settings::load()["paths"];
            let changed: Map<String, Value> = paths
                .iter()
                .filter(|(k, v)| current[k.as_str()] != **v)
                .map(|(k, v)| (k.clone(), v.clone()))
                .collect();
            paths.extend(library::clean_paths(&changed)?);
        }
        Ok(all_settings(settings::save(&patch)?))
    })
    .await
}

/// The settings, the remembered window and the folders of the viewer; nothing else.
fn reset_settings() -> Reply {
    reset::reset_settings()?;
    Ok(all_settings(settings::load()))
}

fn yes() -> bool {
    true
}

#[derive(Deserialize)]
struct ResetData {
    #[serde(default)]
    confirm: bool,
    #[serde(default = "yes")]
    exports: bool,
}

#[derive(Deserialize)]
struct ResetPreview {
    #[serde(default = "yes", deserialize_with = "flag")]
    exports: bool,
}

/// What a data reset would remove.
async fn preview_reset(Q(q): Q<ResetPreview>) -> Reply<Json<Value>> {
    told(move || {
        let c = config::get();
        let targets = reset::data_targets(&c, q.exports);
        let bytes: u64 = targets.iter().take(200).map(|p| folder_size(p, 2.0)).sum();
        let exports = if q.exports {
            c.exports().display().to_string()
        } else {
            String::new()
        };
        Ok(json!({"count": targets.len(), "exports": exports, "bytes": bytes}))
    })
    .await
}

/// The exports, the conversions and every cache. Settings, games, tools and names stay.
async fn start_reset(State(app): S, Body(b): Body<ResetData>) -> Reply<Json<Value>> {
    told(move || {
        if !b.confirm {
            return Err(Fail::bad("Confirmation requise"));
        }
        let me = app.clone();
        let new = Spec::new("maintenance", "Réinitialisation des données", "").locked();
        let id = app.jobs.start(new, move |h| {
            me.renew(false); // catalogs and caches release their files first
            let r = reset::reset_data(&config::get(), b.exports, &|d, t| h.count(d, t), &h.cancel);
            for line in r["errors"].as_array().into_iter().flatten().take(20) {
                h.say(line.as_str().unwrap_or_default());
            }
            me.renew(false);
            Ok(json!({"supprimés": r["removed"], "échecs": r["failed"]}))
        })?;
        Ok(json!({"job": id}))
    })
    .await
}

/// Where omni keeps its files: the Omni folder, its `workspace` and its `exports`.
fn home() -> Value {
    let c = config::get();
    let low = c.home().display().to_string().to_lowercase();
    let synced = ["onedrive", "dropbox", "google drive"].iter().any(|w| low.contains(w));
    let pending = config::pending_home()
        .map(|p| p.display().to_string())
        .unwrap_or_default();
    json!({"home": c.home(), "workspace": c.workspace, "exports": c.exports(), "default": config::default_home(),
           "pending": pending, "synced": synced})
}

#[derive(Deserialize)]
struct Move {
    #[serde(default)]
    path: String,
}

/// Ask for the Omni folder to move: carried out at the next start, before any file is open.
fn move_home(path: &str) -> Reply {
    let target = if path.is_empty() {
        config::default_home()
    } else {
        PathBuf::from(path)
    };
    if !target.is_absolute() {
        return Err(Fail::bad("Chemin absolu attendu"));
    }
    let (current, wanted) = (files::resolve(&config::get().home()), files::resolve(&target));
    if wanted == current {
        config::cancel_home_request()?;
    } else if wanted.starts_with(&current) {
        return Err(Fail::bad("Le nouveau dossier ne peut pas être dans l’ancien"));
    } else if !files::children(&target).is_empty() {
        return Err(Fail::bad("Le dossier choisi n’est pas vide"));
    } else {
        config::request_home(&target)?;
    }
    Ok(home())
}

fn cancel_move() -> Reply {
    config::cancel_home_request()?;
    Ok(home())
}

/// Download the installer (its signature is checked) and run it: it closes omni and starts the new version.
fn install_update(app: &Shared) -> Reply {
    let info = update::check(true);
    if info["available"] != true {
        let why = info["error"]
            .as_str()
            .filter(|e| !e.is_empty())
            .unwrap_or("omni est à jour");
        return Err(Fail::conflict(why));
    }
    if app.jobs.live("", "").iter().any(|j| j["kind"] != "maintenance") {
        return Err(Fail::conflict(
            "Des travaux sont en cours : mets à jour quand ils sont terminés",
        ));
    }
    let me = app.clone();
    let label = format!("Mise à jour {}", info["latest"].as_str().unwrap_or_default());
    let id = app
        .jobs
        .start(Spec::new("maintenance", label, "").dedupe("update"), move |h| {
            let file = h.task(|t| update::download(&info, t))?;
            h.say("Installation : omni va se fermer puis redémarrer");
            update::install(&file)?;
            later(&me, 4000);
            Ok(json!({"installateur": files::file_name(&file)}))
        })?;
    Ok(json!({"job": id}))
}

// ---- jobs ----------------------------------------------------------------------------------------------------
/// The list of jobs, sent whenever something changes, four times a second at most.
fn stream(app: Shared) -> Response {
    let changes = app.jobs.changes();
    let next = |(app, mut changes, first): (Shared, tokio::sync::watch::Receiver<u64>, bool)| async move {
        if !first {
            changes.changed().await.ok()?;
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
        changes.borrow_and_update();
        let (a, list) = (app.clone(), move || Ok(json!(app.jobs.recent(30, 0)).to_string()));
        let data = off(list).await.ok()?;
        Some((
            Ok::<_, Infallible>(Event::default().event("jobs").data(data)),
            (a, changes, false),
        ))
    };
    let events = futures_util::stream::unfold((app, changes, true), next);
    let alive = KeepAlive::new().interval(Duration::from_secs(15)).text("ping");
    let headers = [
        (header::CACHE_CONTROL, "no-cache"),
        (header::HeaderName::from_static("x-accel-buffering"), "no"),
    ];
    (headers, Sse::new(events).keep_alive(alive)).into_response()
}

#[derive(Deserialize)]
struct Tail {
    #[serde(default)]
    tail: usize,
}

async fn job(State(app): S, Path(id): Path<String>, Q(q): Q<Tail>) -> Reply<Json<Value>> {
    told(move || app.jobs.get(&id, q.tail.min(300))).await
}

#[derive(Deserialize)]
struct Results {
    #[serde(default)]
    offset: usize,
    #[serde(default)]
    limit: Option<usize>,
    #[serde(default)]
    status: Option<String>,
    #[serde(default)]
    cause: String,
    #[serde(default)]
    scope: String,
}

async fn results(State(app): S, Path(id): Path<String>, Q(q): Q<Results>) -> Reply<Json<Value>> {
    let status = q.status.unwrap_or_default();
    told(move || {
        app.jobs
            .results(&id, q.offset, q.limit.unwrap_or(100).min(500), &status, &q.cause)
    })
    .await
}

async fn report(State(app): S, Path(id): Path<String>, Q(q): Q<Results>) -> Reply<Json<Value>> {
    told(move || app.jobs.report(&id, q.status.as_deref().unwrap_or("FAILED"))).await
}

async fn retry(State(app): S, Path(id): Path<String>, Q(q): Q<Results>) -> Reply<Json<Value>> {
    told(move || {
        let scope = if q.scope.is_empty() { "failed" } else { &q.scope };
        app.again(&app.jobs.again(&id, scope, &q.cause)?)
    })
    .await
}

// ---- a game --------------------------------------------------------------------------------------------------
/// Bytes under a folder (or of a file); stops after `budget` seconds, an estimate is enough.
fn folder_size(path: &FsPath, budget: f64) -> u64 {
    if path.is_file() {
        return files::size(path);
    }
    let start = Instant::now();
    let (mut total, mut left) = (0, vec![path.to_path_buf()]);
    while let Some(dir) = left.pop() {
        if start.elapsed().as_secs_f64() > budget {
            break;
        }
        for e in std::fs::read_dir(dir).into_iter().flatten().flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => left.push(e.path()),
                Ok(t) if t.is_file() => total += e.metadata().map_or(0, |m| m.len()),
                _ => {}
            }
        }
    }
    total
}

fn info(app: &Shared, sid: &str) -> Reply {
    let caps = app.capabilities(sid)?;
    let link = deploy::link_path(&config::get(), sid);
    let assets = if caps.iter().any(|c| c == "props") {
        app.catalog(sid)?.count()
    } else {
        0
    };
    Ok(
        json!({"id": sid, "title": sources::describe(sid)?["title"], "capabilities": caps, "assets": assets,
              "deployed": link.exists(), "link": link}),
    )
}

/// Figures of the home page: catalogs, what is converted, what is exported, the addon.
fn overview(app: &Shared, sid: &str) -> Reply {
    let source = app.source(sid)?;
    let d = sources::describe(sid)?;
    let caps = app.capabilities(sid)?;
    let has = |c: &str| caps.iter().any(|x| x == c);
    let cfg = config::get();
    let conv = app.converted(sid);
    let characters = conv.iter().filter(|p| p.contains("/pm/")).count();
    let mut out = json!({"id": sid, "title": d["title"], "description": d["description"], "capabilities": caps});
    if has("props") {
        let c = app.catalog(sid)?;
        out["props"] = json!({"total": c.count(), "named": c.total(&Default::default())?,
                              "converted": conv.len() - characters});
    }
    if has("characters") {
        out["characters"] = json!({"total": source.characters().len(), "built": characters});
    }
    if let Some(t) = app.textures(sid)? {
        out["textures"] = super::textures::state(&t)?;
    }
    if has("sounds") {
        out["sounds"] = super::sounds::overview(&cfg.sounds_dir(sid));
    }
    let link = deploy::link_path(&cfg, sid);
    let gma = cfg.gma_path(sid);
    let gma_there = gma.is_file();
    let mut addon = json!({
        "path": cfg.addon_dir(sid), "deployed": link.exists(), "link": link, "models": conv.len(),
        "gma": if gma_there { gma.display().to_string() } else { String::new() }, "gma_bytes": files::size(&gma),
    });
    let sizes = measured(app, sid);
    if let (Some(a), Some(s)) = (addon.as_object_mut(), sizes.as_object()) {
        a.extend(s.clone());
    }
    out["addon"] = addon;
    out["jobs"] = app
        .jobs
        .recent(12, 0)
        .into_iter()
        .filter(|j| j["source"] == sid)
        .take(6)
        .collect();
    Ok(out)
}

/// Sizes of the addon and of the previews, measured in the background every two minutes.
fn measured(app: &Shared, sid: &str) -> Value {
    let unknown = json!({"addon": null, "previews": null});
    let mut sizes = app.sizes.lock();
    let old = sizes.get(sid).cloned();
    if old.as_ref().is_none_or(|o| o.0.elapsed() > Duration::from_secs(120)) {
        let known = old.map_or(unknown, |o| o.1);
        sizes.insert(sid.into(), (Instant::now(), known.clone()));
        let (app, sid) = (app.clone(), sid.to_string());
        std::thread::spawn(move || {
            let c = config::get();
            let (addon, previews) = (
                folder_size(&c.addon_dir(&sid), 30.0),
                folder_size(&c.previews().join(&sid), 10.0),
            );
            let v = json!({"addon": addon, "previews": previews});
            app.sizes.lock().insert(sid, (Instant::now(), v));
        });
        return known;
    }
    old.map_or(unknown, |o| o.1)
}

fn storage(app: &Shared, sid: &str) -> Reply {
    app.known(sid)?;
    let c = config::get();
    Ok(
        json!({"addon": folder_size(&c.addon_dir(sid), 3.0), "previews": folder_size(&c.previews(), 3.0),
              "audio": folder_size(&c.sounds_dir(sid), 6.0), "cache": folder_size(&c.cache(), 3.0),
              "path": c.workspace, "exports": c.exports()}),
    )
}

#[derive(Deserialize)]
struct Link {
    #[serde(default, deserialize_with = "flag")]
    remove: bool,
}

/// Link the addon into Garry's Mod, or remove the link.
async fn link(State(app): S, Path(sid): Path<String>, Q(q): Q<Link>) -> Reply<Json<Value>> {
    told(move || {
        app.known(&sid)?;
        let c = config::get();
        let title = sources::describe(&sid)?["title"].as_str().unwrap_or(&sid).to_string();
        let done = if q.remove {
            deploy::undeploy(&c, &sid)
        } else {
            deploy::deploy(&c, &sid, &title)
        };
        done.map(|m| json!({"message": m}))
            .map_err(|e| Fail::bad(format!("{e:#}")))
    })
    .await
}

fn pack(app: &Shared, sid: &str) -> Reply {
    app.known(sid)?;
    let game = sid.to_string();
    let id = app
        .jobs
        .start(Spec::new("maintenance", "Paquet .gma", sid).locked(), move |_| {
            let f = deploy::build_gma(&config::get(), &game)?;
            Ok(json!({"path": f, "bytes": files::size(&f)}))
        })?;
    Ok(json!({"job": id}))
}

fn clear(app: &Shared, sid: &str) -> Reply {
    app.known(sid)?;
    let dir = config::get().previews();
    let _ = std::fs::remove_dir_all(dir.join(sid));
    for f in files::children(&dir).iter().filter(|f| files::ext(f) == ".glb") {
        let _ = files::remove_file(f); // those of omni 1.x
    }
    app.sizes.lock().remove(sid);
    Ok(json!({"ok": true}))
}

fn rebuild(app: &Shared, sid: &str) -> Reply {
    let (source, cat) = (app.need(sid, "props")?, app.catalog(sid)?);
    let id = app.jobs.start(
        Spec::new("maintenance", "Catalogue des props", sid).locked(),
        move |_| Ok(json!({"assets": cat.build(true, || source.catalog_rows())?})),
    )?;
    Ok(json!({"job": id}))
}

/// Is Garry's Mod open (its files are locked then) and installed.
fn gmod_status() -> Value {
    json!({"running": windows::gmod_running(), "installed": config::get().gmod.join("garrysmod").is_dir()})
}

#[derive(Deserialize)]
struct Launch {
    #[serde(default)]
    model: String,
    #[serde(default)]
    kind: Option<String>,
}

/// Open a converted model in Garry's Mod.
async fn launch(State(app): S, Path(sid): Path<String>, Body(b): Body<Launch>) -> Reply<Json<Value>> {
    told(move || {
        app.known(&sid)?;
        let kind = b.kind.as_deref().unwrap_or("prop");
        gmod::launch(&config::get(), &sid, &b.model, kind).map_err(|e| Fail::missing(format!("{e:#}")))
    })
    .await
}

// ---- pictures ------------------------------------------------------------------------------------------------
const MAX_SHOT: usize = 40 << 20;

#[derive(Deserialize)]
struct Shot {
    #[serde(default)]
    path: String,
}

#[derive(Deserialize)]
struct NewShot {
    #[serde(default)]
    name: String,
    #[serde(default = "yes", deserialize_with = "flag")]
    copy: bool,
}

/// A picture made by the interface, kept in the workspace and put on the clipboard.
async fn save_shot(Q(q): Q<NewShot>, data: axum::body::Bytes) -> Reply<Json<Value>> {
    told(move || {
        if !data.starts_with(b"\x89PNG\r\n\x1a\n") {
            return Err(Fail::bad("Image PNG attendue"));
        }
        let name = crate::naming::slug(&q.name, 60);
        let name = if name.is_empty() { "omni" } else { &name };
        let file = config::get()
            .screenshots()
            .join(format!("{name}-{}.png", logs::stamp()));
        files::write(&file, &data)?;
        let copied = q.copy && windows::copy_image(&file);
        Ok(json!({"path": file, "name": files::file_name(&file), "copied": copied}))
    })
    .await
}

fn shot(path: &str) -> Reply<PathBuf> {
    let name = files::file_name(FsPath::new(path));
    let file = files::within(&config::get().screenshots(), &name).filter(|f| f.is_file());
    file.ok_or_else(|| Fail::missing("Introuvable"))
}

fn reveal_shot(path: &str) -> Reply {
    let folder = config::get().screenshots();
    std::fs::create_dir_all(&folder)?;
    windows::reveal(&if path.is_empty() { folder } else { shot(path)? })?;
    Ok(json!({"ok": true}))
}

fn copy_shot(path: &str) -> Reply {
    Ok(json!({"copied": windows::copy_image(&shot(path)?)}))
}
