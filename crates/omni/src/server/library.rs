//! The game library (what is added, what Steam offers) and the setup: folders, and the long steps as jobs.

use std::path::{Path as FsPath, PathBuf};

use axum::extract::{Path, State};
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Map, Value};

use super::jobs::{Handle, Spec};
use super::{flag, picked, told, Body, Fail, Reply, Shared, Q, S};
use crate::progress::Task;
use crate::{config, games, settings, setup, sources, windows};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route(
            "/api/games",
            get(|State(a): S| told(move || Ok(list(&a)))).post(add_folder),
        )
        .route("/api/games/pick", post(|State(a): S| told(move || pick(&a))))
        .route(
            "/api/games/{sid}",
            delete(|Path(id): Path<String>| told(move || remove(&id))),
        )
        .route(
            "/api/games/{sid}/status",
            get(|Path(id): Path<String>| told(move || Ok(games::status(&id)))),
        )
        .route(
            "/api/games/{sid}/prepare",
            post(|State(a): S, Path(id): Path<String>| told(move || prepare_one(&a, &id))),
        )
        .route("/api/setup/status", get(|| told(|| Ok(setup::status()))))
        .route("/api/setup/detect", post(|| told(detect)))
        .route(
            "/api/setup/paths",
            post(|Body(b): Body<Map<String, Value>>| told(move || set_paths(&b))),
        )
        .route(
            "/api/setup/pick",
            post(|Q(q): Q<Kind>| told(move || pick_folder(&q.kind))),
        )
        .route("/api/setup/estimate", get(|| told(estimate)))
        .route("/api/setup/extract", post(|State(a): S| told(move || extract(&a))))
        .route("/api/setup/auto", post(|State(a): S| told(move || everything(&a))))
        .route("/api/setup/names", post(names))
        .route("/api/setup/studiomdl", post(|State(a): S| told(move || compiler(&a))))
}

// ---- games ---------------------------------------------------------------------------------------------------
/// The library, each game with its preparation (`ready`: it can be opened now), and what Steam has more.
fn list(_: &Shared) -> Value {
    let known = sources::ids();
    let one = |g: games::Game| {
        let (st, known) = (games::status(&g.id), known.contains(&g.id));
        let mut v = json!(g);
        v["known"] = known.into();
        v["ready"] = (known && st["ready"] == true).into();
        v["status"] = st;
        v
    };
    json!({"games": games::load().into_iter().map(one).collect::<Vec<_>>(), "candidates": games::scan_steam()})
}

/// Prepare a game in the background: omni needs nothing else than its folder. `None` when there is nothing to do.
pub fn prepare(app: &Shared, id: &str) -> Reply<Option<String>> {
    let Some(g) = games::get(id).filter(|g| g.supported && id != games::BUILTIN) else {
        return Ok(None);
    };
    let (me, game) = (app.clone(), id.to_string());
    let new = Spec::new("setup", format!("Préparation : {}", g.title), id)
        .total(4)
        .dedupe(format!("prepare:{id}"));
    let job = app.jobs.start(new, move |h| {
        let done = h.task(|t| games::prepare(&game, t))?;
        me.renew(false);
        Ok(done)
    })?;
    Ok(Some(job))
}

fn prepare_one(app: &Shared, id: &str) -> Reply {
    if games::get(id).is_none() {
        return Err(Fail::missing("Jeu inconnu"));
    }
    let job = prepare(app, id)?.ok_or_else(|| Fail::bad("Ce jeu ne se prépare pas ici"))?;
    Ok(json!({"job": job}))
}

#[derive(Deserialize)]
struct Folder {
    path: String,
}

fn add(app: &Shared, path: &str) -> Reply {
    let g = games::add(FsPath::new(path.trim().trim_matches('"'))).map_err(|e| Fail::bad(format!("{e:#}")))?;
    let mut out = json!(g);
    // already being prepared: the game is added all the same
    out["job"] = json!(prepare(app, &g.id).ok().flatten());
    Ok(out)
}

async fn add_folder(State(app): S, Body(b): Body<Folder>) -> Reply<Json<Value>> {
    told(move || add(&app, &b.path)).await
}

/// The folder dialog of the system, then what the chosen folder holds.
fn pick(app: &Shared) -> Reply {
    match picked(windows::pick_folder("Dossier du jeu"))?["path"].as_str() {
        Some(path) if !path.is_empty() => add(app, path),
        _ => Ok(json!({"cancelled": true})),
    }
}

fn remove(id: &str) -> Reply {
    match games::remove(id)? {
        true => Ok(json!({"ok": true})),
        false => Err(Fail::missing("Jeu inconnu")),
    }
}

// ---- setup ---------------------------------------------------------------------------------------------------
/// Locations outside of omni, checked and normalised (empty = automatic): folders must exist, the compiler must be an
/// existing `.exe` given by its full path, the game folder must hold its packages. omni runs these programs, so no route
/// may store an arbitrary one.
pub fn clean_paths(paths: &Map<String, Value>) -> Reply<Map<String, Value>> {
    let mut out = Map::new();
    for (key, value) in paths {
        let Some(text) = value.as_str() else { continue };
        let mut path = text.trim().trim_matches('"').to_string();
        let p = FsPath::new(&path).to_path_buf();
        if !path.is_empty() {
            match key.as_str() {
                "game" | "gmod" if !p.is_dir() => return Err(Fail::bad(format!("Ce dossier n’existe pas : {path}"))),
                "studiomdl" if !(p.is_absolute() && crate::files::ext(&p) == ".exe" && p.is_file()) => {
                    let why = "Programme introuvable (chemin complet d’un .exe attendu)";
                    return Err(Fail::bad(format!("{why} : {path}")));
                }
                "game" => {
                    let (runtime, _) = setup::game_packages(&p).ok_or_else(|| {
                        let why = "Aucun fichier chunk*.rpkg trouvé : choisis le dossier du jeu (il contient \
                                   Runtime\\chunk0.rpkg).";
                        Fail::bad(why)
                    })?;
                    path = runtime.display().to_string();
                }
                _ => {}
            }
        }
        out.insert(key.clone(), path.into());
    }
    Ok(out)
}

fn set_paths(paths: &Map<String, Value>) -> Reply {
    settings::save(&json!({"paths": clean_paths(paths)?}))?;
    Ok(setup::status())
}

/// The game and Garry's Mod in the Steam libraries; a game that is found becomes the configured one.
fn detect() -> Reply {
    let mut found = Map::new();
    let c = config::get();
    if let Some(g) = setup::detect_game() {
        let path = g.display().to_string();
        if c.game.is_none() {
            settings::save(&json!({"paths": {"game": path}}))?;
        }
        found.insert("game".into(), path.into());
    }
    if c.gmod.join("garrysmod").is_dir() {
        found.insert("gmod".into(), c.gmod.display().to_string().into());
    }
    Ok(json!({"found": found, "status": setup::status()}))
}

#[derive(Deserialize)]
struct Kind {
    #[serde(default)]
    kind: String,
}

fn pick_folder(kind: &str) -> Reply {
    picked(windows::pick_folder(match kind {
        "gmod" => "Dossier de Garry’s Mod",
        "game" | "" => "Dossier du jeu (contient Runtime\\chunk0.rpkg)",
        _ => "Choisir un dossier",
    }))
}

fn game_folder() -> Reply<PathBuf> {
    setup::game_folder().ok_or_else(|| Fail::bad("Choisis d’abord le dossier du jeu"))
}

fn estimate() -> Reply {
    let found = setup::game_folder().as_deref().and_then(setup::game_packages);
    let (_, packages) = found.ok_or_else(|| Fail::missing("Jeu introuvable"))?;
    Ok(setup::estimate(&packages)?)
}

/// A setup step as a job; `renew` when what the catalogs are made from changes.
fn step(
    app: &Shared,
    kind: &str,
    label: &str,
    renew: bool,
    run: impl FnOnce(&Task) -> anyhow::Result<Value> + Send + 'static,
) -> Reply {
    let me = app.clone();
    let id = app.jobs.start(
        Spec::new("setup", label, "").dedupe(format!("setup:{kind}")),
        move |h: &Handle| {
            let done = h.task(run)?;
            if renew {
                me.renew(true);
            }
            Ok(done)
        },
    )?;
    Ok(json!({"job": id}))
}

fn extract(app: &Shared) -> Reply {
    let game = game_folder()?;
    step(app, "extract", "Extraction des ressources du jeu", true, move |t| {
        setup::extract_assets(&game, t)
    })
}

#[derive(Deserialize)]
struct Names {
    /// The newest list instead of the one omni was tested with.
    #[serde(default, deserialize_with = "flag")]
    latest: bool,
}

async fn names(State(app): S, Q(q): Q<Names>) -> Reply<Json<Value>> {
    told(move || {
        step(&app, "names", "Liste des noms (Bond-Hashes)", true, move |t| {
            setup::fetch_names(q.latest, t, sources::reset)
        })
    })
    .await
}

fn compiler(app: &Shared) -> Reply {
    step(
        app,
        "studiomdl",
        "Compilateur de modèles (StudioMDL-CE)",
        false,
        setup::fetch_studiomdl,
    )
}

/// Everything that is missing, in order: the game's resources, the names, the model compiler, Garry's Mod. Steps already
/// done are skipped, so it is also the "repair" button.
fn everything(app: &Shared) -> Reply {
    let game = game_folder()?;
    let me = app.clone();
    let new = Spec::new("setup", "Installation du jeu", "")
        .total(100)
        .dedupe("setup:auto");
    let id = app.jobs.start(new, move |h| {
        let st = setup::status();
        let missing = |key: &str| !setup::ok(&st[key]);
        let mut base = 0;
        let mut done = Vec::new();
        for (key, weight, label) in [
            ("assets", 80, "Extraction des ressources du jeu…"),
            ("names", 10, "Noms des ressources…"),
            ("studiomdl", 10, "Compilateur de modèles…"),
        ] {
            h.cancel.check()?;
            if missing(key) {
                h.say(label);
                let task = Task {
                    say: &|m| h.say(m),
                    stage: &|label, _| h.say(label),
                    count: &|d, t| h.count(base + weight * d / t.max(1), 100),
                    cancel: h.cancel.clone(),
                };
                match key {
                    "assets" => setup::extract_assets(&game, &task)?,
                    "names" => setup::fetch_names(false, &task, sources::reset)?,
                    _ => setup::fetch_studiomdl(&task)?,
                };
                done.push(key);
            }
            base += weight;
        }
        let gmod = &config::get().gmod;
        if gmod.join("garrysmod").is_dir() && settings::text("paths", "gmod").is_empty() {
            settings::save(&json!({"paths": {"gmod": gmod}}))?;
            h.say("Garry’s Mod détecté et enregistré");
        }
        me.renew(true);
        let end = setup::status();
        let steps = if done.is_empty() {
            "rien à faire".into()
        } else {
            done.join(", ")
        };
        Ok(json!({"étapes": steps, "prêt": end["ready"], "conversion": end["can_convert"]}))
    })?;
    Ok(json!({"job": id}))
}
