//! Preparing an Unreal game once it is added: everything omni needs is fetched or derived from the game folder.
//!
//! Steps (each skipped when already done, so preparing again is also the repair after a game update):
//!
//! * oodle      Epic's Oodle decompressor, downloaded and checked (SHA-256), shared by every Unreal game
//! * mappings   the property layouts, read from the shipping executable (cached with its size and date)
//! * index      the containers are opened and the packages of each asset class listed (cached with their dates)
//! * catalog    the props catalog and the playable characters (humanoid skeletal meshes)

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::{json, Value};

use super::{game, Unreal};
use crate::games::Game;
use crate::progress::Task;
use crate::sources::{self, Source};
use crate::{catalog, config, files};

fn state_file(g: &Game) -> PathBuf {
    config::get().game_dir(&g.id).join("state.json")
}

/// Name, size and date of the containers.
pub fn signature(g: &Game) -> Value {
    let mut all = files::children(Path::new(g.paks.as_deref().unwrap_or("")));
    all.retain(|p| files::ext(p) == "utoc");
    files::signature(&all)
}

/// What is done; ready once everything was prepared for the game files as they are now.
pub fn status(g: &Game) -> Value {
    let state = files::read_json(&state_file(g)).unwrap_or_default();
    let current = state["sig"] == signature(g);
    let done = |k: &str| state[k] == true && current;
    let mappings = config::get().game_dir(&g.id).join("mappings.txt").is_file();
    let steps = [
        (
            "oodle",
            "Décompresseur Oodle",
            game::oodle_path().is_file() || !cfg!(windows),
        ),
        ("mappings", "Structures du jeu (exécutable ou .usmap)", mappings),
        ("index", "Index des ressources", done("index")),
        ("catalog", "Catalogue des modèles et personnages", done("catalog")),
    ];
    let ready = steps.iter().all(|s| s.2);
    let steps = steps.map(|(key, label, ok)| json!({"key": key, "label": label, "ok": ok}));
    json!({"steps": steps, "ready": ready, "updated": !state.is_null() && !current,
           "prepared_at": state["when"].as_f64().unwrap_or(0.0)})
}

pub fn run(g: &Game, task: &Task) -> Result<Value> {
    let sig = signature(g);
    let step = |i: u64, label: &str| {
        task.cancel.check()?;
        (task.say)(&format!("{label}…"));
        (task.count)(i, 4);
        anyhow::Ok(())
    };
    step(0, "Oodle")?;
    game::ensure_oodle(task)?;
    step(1, "Lecture des structures du jeu")?;
    game::forget(Some(&g.id));
    game::mappings(g, task)?;
    step(2, "Ouverture des conteneurs et index des ressources")?;
    sources::reset();
    let src = Unreal::open(g);
    let classes = [
        "StaticMesh",
        "SkeletalMesh",
        "Texture2D",
        "SoundWave",
        "Material",
        "MaterialInstanceConstant",
    ];
    let mut counts = Vec::new();
    for c in classes {
        counts.push(src.index(c)?.len());
    }
    let said: Vec<String> = classes.iter().zip(&counts).map(|(c, n)| format!("{n} {c}")).collect();
    (task.say)(&said.join(", "));
    step(3, "Catalogue des modèles et des personnages")?;
    let models = catalog::of(&g.id)?.build(true, || src.catalog_rows())?;
    let characters = src.characters().len();
    (task.say)(&format!("{models} modèles, {characters} personnages jouables"));
    files::write_json(
        &state_file(g),
        &json!({"sig": sig, "when": files::now(), "index": true, "catalog": true}),
    )?;
    (task.count)(4, 4);
    Ok(json!({"modèles": models, "personnages": characters, "textures": counts[2], "sons": counts[3]}))
}
