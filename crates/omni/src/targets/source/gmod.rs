//! Garry's Mod next to omni: is it running (file locks), and open a converted model in it.
//!
//! Opening: omni writes `garrysmod/data/omni_spawn.txt` (`<kind>\t<model path>`) and starts GMod through Steam on a map;
//! the addon's `omni_spawn.lua` reads the file when the player joins and spawns the prop in front of them (or puts the
//! playermodel on them). In a game that is already running the same script answers to the console command `omni_spawn`
//! (the addon's Lua is loaded when a map starts, so change map once after the first deploy).

use std::path::Path;

use anyhow::{bail, Result};
use serde_json::{json, Value};

use crate::config::Config;
use crate::{files, windows};

const MAP: &str = "gm_construct";
const STEAM_APP: u32 = 4000;
const SPAWN_LUA: &str = include_str!("../../../assets/omni_spawn.lua");

/// The Lua script is part of the addon (written once, refreshed when its text changes).
pub fn ensure_spawn_script(addon: &Path) -> Result<()> {
    let p = addon.join("lua").join("autorun").join("server").join("omni_spawn.lua");
    files::write_if_changed(&p, SPAWN_LUA)?;
    Ok(())
}

/// Start GMod on a map with `model` ready to spawn. `model` is `models/omni/...mdl` (as the addon names it).
pub fn launch(cfg: &Config, source_id: &str, model: &str, kind: &str) -> Result<Value> {
    if kind != "prop" && kind != "player" {
        bail!("kind must be prop or player");
    }
    let addon = cfg.addon_dir(source_id);
    let inside = !model.split(['/', '\\']).any(|p| p == "..");
    if !inside || !model.starts_with("models/") || !model.ends_with(".mdl") || !addon.join(model).is_file() {
        bail!("modèle introuvable dans l’addon : {model}");
    }
    let game = cfg.gmod.join("garrysmod");
    if !game.is_dir() {
        bail!("Garry's Mod est introuvable : renseigne son dossier dans les réglages");
    }
    ensure_spawn_script(&addon)?;
    files::write(&game.join("data").join("omni_spawn.txt"), format!("{kind}\t{model}"))?;
    let already = windows::gmod_running();
    if !already {
        windows::open_url(&format!("steam://run/{STEAM_APP}//+map%20{MAP}"))?;
    }
    let hint = if already {
        "GMod est déjà ouvert : change de map puis tape « omni_spawn » dans la console."
    } else {
        "GMod démarre sur gm_construct : le modèle apparaît devant toi."
    };
    Ok(json!({"running": already, "map": MAP, "hint": hint}))
}
