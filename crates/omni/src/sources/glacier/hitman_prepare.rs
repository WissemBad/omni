//! Preparing HITMAN World of Assassination once its folder is added (nothing is extracted).
//!
//! Steps (skipped when done; preparing again after a game update re-reads the package tables):
//!
//! * packages   every chunk*.rpkg / patch of Runtime opened in place (tables only)
//! * names      the readable resource paths (glacier-modding/Hitman-Hashes, MIT), turned into a lookup database
//! * catalog    the props catalog and the outfits offered as playermodels

use std::path::PathBuf;

use anyhow::Result;
use serde_json::{json, Value};

use crate::games::Game;
use crate::progress::Task;
use crate::sources::{self, Source};
use crate::{catalog, config, files, setup};

const NAMES_REPO: &str = "glacier-modding/Hitman-Hashes";
/// Tag and SHA-256 of the archive.
const NAMES_RELEASE: (&str, &str) = (
    "v378",
    "d589341ab5e29b79125cd2d4f7a8908eca7a3d1a05aadfc09352195fe2b1aa8a",
);

pub fn names_dir(id: &str) -> PathBuf {
    config::get().game_dir(id).join("names")
}

fn state_file(g: &Game) -> PathBuf {
    config::get().game_dir(&g.id).join("state.json")
}

/// Name, size and date of each package: an updated game is prepared again.
fn signature(g: &Game) -> Value {
    let packages = setup::game_packages(g.root.as_ref()).map(|p| p.1).unwrap_or_default();
    files::signature(&packages)
}

pub fn status(g: &Game) -> Value {
    let state = files::read_json(&state_file(g)).unwrap_or_default();
    let current = !state.is_null() && state["sig"] == signature(g);
    let done = |k: &str| state[k] == true && current;
    let names = files::size(&names_dir(&g.id).join("hash_list.txt")) > 1_000_000;
    let steps = [
        ("packages", "Paquets du jeu (lecture directe)", done("packages")),
        ("names", "Noms des ressources (Hitman-Hashes)", names),
        ("catalog", "Catalogue des modèles et personnages", done("catalog")),
    ];
    let ready = steps.iter().all(|s| s.2);
    let steps = steps.map(|(key, label, ok)| json!({"key": key, "label": label, "ok": ok}));
    json!({"steps": steps, "ready": ready, "updated": !state.is_null() && !current})
}

/// The names (pinned release, or with `latest` the newest one checked against its published SHA-256).
pub fn fetch_names(id: &str, latest: bool, task: &Task) -> Result<()> {
    let d = names_dir(id);
    std::fs::create_dir_all(&d)?;
    sources::reset();
    setup::fetch_hash_list(NAMES_REPO, NAMES_RELEASE, &d, latest, task)?;
    files::remove_file(&d.join("names.sqlite"))?;
    Ok(())
}

pub fn run(g: &Game, task: &Task) -> Result<Value> {
    let sig = signature(g);
    let step = |i: u64, label: &str| {
        task.cancel.check()?;
        (task.say)(&format!("{label}…"));
        (task.count)(i, 3);
        anyhow::Ok(())
    };
    step(0, "Ouverture des paquets du jeu")?;
    sources::reset();
    if status(g)["steps"][1]["ok"] != true {
        step(1, "Noms des ressources")?;
        fetch_names(&g.id, false, task)?;
    }
    let src = super::Glacier::hitman(g)?;
    let store = src.archive.store();
    let types = store.as_ref().map(|s| s.types()).unwrap_or_default();
    let n = |k: &str| types.get(k).copied().unwrap_or(0);
    let (all, packages) = store.as_ref().map_or((0, 0), |s| (s.len(), s.packages.len()));
    (task.say)(&format!(
        "{all} ressources dans {packages} paquets ({} PRIM, {} TEXT, {} MATI)",
        n("PRIM"),
        n("TEXT"),
        n("MATI")
    ));
    src.names.name(0); // builds the names database once
    step(2, "Catalogue des modèles et des personnages")?;
    let models = catalog::of(&g.id)?.build(true, || src.catalog_rows())?;
    let characters = src.characters().len();
    (task.say)(&format!("{models} modèles, {characters} tenues"));
    files::write_json(
        &state_file(g),
        &json!({"sig": sig, "when": files::now(), "packages": true, "catalog": true}),
    )?;
    (task.count)(3, 3);
    Ok(json!({"modèles": models, "personnages": characters, "textures": n("TEXT")}))
}
