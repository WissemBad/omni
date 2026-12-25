//! The models named in a list, converted into an addon of their own (see [`crate::subset`]).

use std::collections::HashSet;
use std::path::PathBuf;

use axum::extract::State;
use axum::routing::post;
use axum::{Json, Router};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::jobs::{Request, Spec};
use super::{brief, picked, told, Body, Fail, Reply, Shared, S};
use crate::subset::{self, Entry, Hooks};
use crate::{config, windows};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/subset/resolve", post(resolve))
        .route(
            "/api/subset/pick",
            post(|| told(|| picked(windows::pick_folder("Dossier de l’addon à créer")))),
        )
        .route("/api/subset/run", post(run))
}

#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Selection {
    /// The list, one model per line.
    text: String,
    /// Game tried first when a path names none.
    source: String,
    /// Addon folder to write.
    out: String,
}

/// Models of a list, at most.
const MOST: usize = 20_000;

fn resolved(req: &Selection) -> Reply<Vec<Entry>> {
    let lines = subset::parse(&req.text);
    if lines.is_empty() {
        return Err(Fail::bad("Aucun modèle dans la liste (un chemin .mdl par ligne)"));
    }
    if lines.len() > MOST {
        return Err(Fail::bad("Liste trop longue (20 000 modèles au plus)"));
    }
    Ok(subset::resolve(&lines, &config::get(), &req.source))
}

/// What each line of the list is: its game, prop or player model, or why it cannot be found.
async fn resolve(Body(req): Body<Selection>) -> Reply<Json<Value>> {
    told(move || {
        let entries = resolved(&req)?;
        let mut out = subset::summary(&entries);
        out["entries"] = json!(&entries[..entries.len().min(5000)]);
        Ok(out)
    })
    .await
}

pub fn start(app: &Shared, req: Selection) -> Reply {
    let out = PathBuf::from(req.out.trim());
    if out.as_os_str().is_empty() {
        return Err(Fail::bad("Choisis le dossier de l’addon à créer"));
    }
    if out.exists() && !out.is_dir() {
        return Err(Fail::bad("Ce chemin est un fichier, pas un dossier"));
    }
    let entries: Vec<Entry> = resolved(&req)?.into_iter().filter(Entry::ok).collect();
    let Some(first) = entries.first().map(|e| e.source.clone()) else {
        return Err(Fail::conflict(
            "Aucun modèle de la liste n’a été retrouvé dans les jeux",
        ));
    };
    let new = Spec::new("props", format!("Sélection : {} modèle(s)", entries.len()), &first)
        .total(entries.len())
        .request(Request::new("subset", &first, &req));
    let (me, folder) = (app.clone(), out.display().to_string());
    let id = app.jobs.start(new, move |h| {
        let hooks = Hooks {
            on_result: &|r| h.result(&brief(r)),
            on_plan: &|sizes, workers| h.plan(sizes, workers),
            say: &|m| h.say(m),
            cancel: h.cancel.clone(),
        };
        let done = subset::run(&entries, &out, &config::get(), 0, &hooks);
        // the chosen folder can be the addon of a game
        entries
            .iter()
            .map(|e| e.source.as_str())
            .collect::<HashSet<_>>()
            .into_iter()
            .for_each(|g| me.forget_output(g));
        done
    })?;
    Ok(json!({"job": id, "folder": folder}))
}

async fn run(State(app): S, Body(req): Body<Selection>) -> Reply<Json<Value>> {
    told(move || start(&app, req)).await
}
