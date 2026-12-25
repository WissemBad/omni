//! Where omni keeps its data and finds the outside world (the game, Garry's Mod, tools).
//!
//! The application holds no user data. Everything the user owns or derives lives in one **Omni folder**
//! (`Config::home`), split in two:
//!
//! `workspace/`: what the application manages, nothing the user needs to open:
//!
//! ```text
//! config/      settings.json, games.json, viewer_roots.json, window.json
//! state/       jobs.sqlite (the queue and its history), run.json
//! games/<id>/  per-game catalogs and caches
//! tools/       StudioMDL-CE, Oodle (downloaded, pinned by SHA-256)
//! names/ cache/ sandbox/ preview/ logs/ reports/ updates/ webview/
//! ```
//!
//! `exports/`: what the user takes away, one folder per game:
//!
//! ```text
//! <id>/garrysmod-addon/   the Garry's Mod addon (linked into garrysmod/addons)
//! <id>/gltf/ sounds/ textures/   models for Blender, audio, raw textures
//! <id>/omni_<id>.gma      the workshop archive
//! ```
//!
//! The Omni folder, first match wins: the `OMNI_HOME` (or older `OMNI_ROOT`) environment variable; the choice stored
//! in `%LOCALAPPDATA%\omni\home.json` (set from the settings or `omni-cli home set`); `Documents\Omni`. The exports
//! folder can also be moved on its own (setting `paths.exports`), and the locations of the game, Garry's Mod and
//! StudioMDL are settings too, applied by [`Config::refresh`].

use std::path::{Path, PathBuf};
use std::sync::Arc;

use parking_lot::RwLock;
use serde_json::{Map, Value};

use crate::files;

/// Tiny per-user folder that only remembers where the Omni folder is.
pub fn bootstrap_dir() -> PathBuf {
    let base = std::env::var_os("LOCALAPPDATA")
        .map(PathBuf::from)
        .unwrap_or_else(|| user_dir().join("AppData").join("Local"));
    base.join("omni")
}

pub fn user_dir() -> PathBuf {
    let var = if cfg!(windows) { "USERPROFILE" } else { "HOME" };
    std::env::var_os(var).map(PathBuf::from).unwrap_or_default()
}

pub fn default_home() -> PathBuf {
    crate::windows::documents_dir().join("Omni")
}

pub fn stored_home() -> Option<PathBuf> {
    home_entry("home")
}

/// A move of the Omni folder asked for while omni was running: done at the next start, before any file is open.
pub fn pending_home() -> Option<PathBuf> {
    home_entry("pending")
}

pub fn resolve_home() -> PathBuf {
    if cfg!(test) {
        // the unit tests never read nor write the folder of the person running them
        return std::env::temp_dir().join(format!("omni-tests-{}", std::process::id()));
    }
    env_path("OMNI_HOME")
        .or_else(|| env_path("OMNI_ROOT"))
        .or_else(stored_home)
        .unwrap_or_else(default_home)
}

fn env_path(name: &str) -> Option<PathBuf> {
    std::env::var_os(name).filter(|v| !v.is_empty()).map(PathBuf::from)
}

fn home_entry(key: &str) -> Option<PathBuf> {
    let v = home_file().get(key)?.as_str()?.to_string();
    (!v.is_empty()).then(|| PathBuf::from(v))
}

fn home_file() -> Map<String, Value> {
    match files::read_json(&bootstrap_dir().join("home.json")) {
        Some(Value::Object(m)) => m,
        _ => Map::new(),
    }
}

fn write_home_file(data: Map<String, Value>) -> std::io::Result<()> {
    let f = bootstrap_dir().join("home.json");
    if data.is_empty() {
        return files::remove_file(&f);
    }
    files::write_json(&f, &Value::Object(data))
}

/// Remember the Omni folder for the next starts (`None` goes back to the default).
pub fn store_home(path: Option<&Path>) -> std::io::Result<()> {
    let mut d = home_file();
    d.shift_remove("pending");
    match path {
        None => {
            d.shift_remove("home");
        }
        Some(p) => {
            d.insert("home".into(), p.display().to_string().into());
        }
    }
    write_home_file(d)
}

pub fn request_home(path: &Path) -> std::io::Result<()> {
    let mut d = home_file();
    d.insert("pending".into(), path.display().to_string().into());
    write_home_file(d)
}

pub fn cancel_home_request() -> std::io::Result<()> {
    let mut d = home_file();
    d.shift_remove("pending");
    write_home_file(d)
}

/// A free folder path for the addon (`wissem/omni`, `import/wissem`...): lower case, letters, digits, `_`, `-`, `/`.
pub fn clean_namespace(value: &str) -> String {
    let mut parts = Vec::new();
    for p in value.replace('\\', "/").split('/') {
        let mut s = String::new();
        let mut gap = false;
        for c in p.trim().to_lowercase().chars() {
            if c.is_ascii_lowercase() || c.is_ascii_digit() || c == '_' || c == '-' {
                if std::mem::take(&mut gap) {
                    s.push('_');
                }
                s.push(c);
            } else {
                gap = true;
            }
        }
        let s = s.trim_matches('_').to_string();
        if !s.is_empty() {
            parts.push(s);
        }
    }
    if parts.is_empty() {
        "omni".into()
    } else {
        parts.join("/")
    }
}

/// `steamapps/common` folders of every Steam library of this PC (registry + libraryfolders.vdf).
pub fn steam_common() -> Vec<PathBuf> {
    crate::windows::steam_libraries()
        .into_iter()
        .map(|l| l.join("steamapps").join("common"))
        .collect()
}

pub fn find_gmod() -> PathBuf {
    for common in steam_common() {
        let g = common.join("GarrysMod");
        if g.join("garrysmod").is_dir() {
            return g;
        }
    }
    env_path("OMNI_STEAM_COMMON")
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)\Steam\steamapps\common"))
        .join("GarrysMod")
}

pub fn find_studiomdl(tools: &Path, configured: &str) -> PathBuf {
    if !configured.is_empty() && Path::new(configured).is_file() {
        return PathBuf::from(configured);
    }
    tools.join("studiomdl-ce").join("cestudiomdl.exe")
}

#[derive(Clone, Debug)]
pub struct Config {
    pub workspace: PathBuf,
    pub exports_override: Option<PathBuf>,
    pub gmod: PathBuf,
    pub studiomdl: PathBuf,
    /// Folder of the models and materials inside the addon: `models/<namespace>/<game>/`.
    pub namespace: String,
    /// Folder of the game (holds `Runtime/*.rpkg`), for the extraction.
    pub game: Option<PathBuf>,
    /// A conversion that writes into another addon folder (see `subset`).
    pub addon_override: Option<PathBuf>,
    /// DXT effort: 0 fast, 1 good, 2 best (setting `textures.encoder`).
    pub encoder: u8,
}

impl Config {
    pub fn at(home: &Path) -> Config {
        let workspace = home.join("workspace");
        Config {
            studiomdl: find_studiomdl(&workspace.join("tools"), ""),
            workspace,
            exports_override: None,
            gmod: find_gmod(),
            namespace: "omni".into(),
            game: None,
            addon_override: None,
            encoder: 2,
        }
    }

    // ------------------------------------------------------------------------------------------ roots
    pub fn home(&self) -> PathBuf {
        self.workspace
            .parent()
            .map(Path::to_path_buf)
            .unwrap_or_else(|| self.workspace.clone())
    }

    pub fn exports(&self) -> PathBuf {
        self.exports_override
            .clone()
            .unwrap_or_else(|| self.home().join("exports"))
    }

    /// Extracted game resources (`Sorted/chunk0/PRIM/...`), only for a game that is extracted instead of read in place.
    pub fn assets_sorted(&self) -> PathBuf {
        self.workspace.join("assets").join("Sorted")
    }

    // ------------------------------------------------------------------------------------ workspace
    pub fn config_dir(&self) -> PathBuf {
        self.workspace.join("config")
    }
    pub fn state_dir(&self) -> PathBuf {
        self.workspace.join("state")
    }
    pub fn screenshots(&self) -> PathBuf {
        self.workspace.join("screenshots")
    }
    pub fn tools(&self) -> PathBuf {
        self.workspace.join("tools")
    }
    pub fn sandbox(&self) -> PathBuf {
        self.workspace.join("sandbox")
    }
    pub fn cache(&self) -> PathBuf {
        self.workspace.join("cache")
    }
    pub fn logs(&self) -> PathBuf {
        self.workspace.join("logs")
    }
    pub fn previews(&self) -> PathBuf {
        self.workspace.join("preview")
    }
    pub fn reports(&self) -> PathBuf {
        self.workspace.join("reports")
    }
    pub fn names_dir(&self) -> PathBuf {
        self.workspace.join("names")
    }
    pub fn hash_list(&self) -> PathBuf {
        self.names_dir().join("hash_list.txt")
    }
    pub fn names_db(&self) -> PathBuf {
        self.names_dir().join("names.sqlite")
    }
    pub fn settings_file(&self) -> PathBuf {
        self.config_dir().join("settings.json")
    }
    pub fn games_file(&self) -> PathBuf {
        self.config_dir().join("games.json")
    }
    pub fn jobs_db(&self) -> PathBuf {
        self.state_dir().join("jobs.sqlite")
    }
    /// Catalogs and caches of one game (never shared between games).
    pub fn game_dir(&self, source_id: &str) -> PathBuf {
        self.workspace.join("games").join(source_id)
    }

    // -------------------------------------------------------------------------------------- exports
    pub fn export_dir(&self, source_id: &str) -> PathBuf {
        self.exports().join(source_id)
    }
    pub fn addon_dir(&self, source_id: &str) -> PathBuf {
        self.addon_override
            .clone()
            .unwrap_or_else(|| self.export_dir(source_id).join("garrysmod-addon"))
    }
    pub fn sounds_dir(&self, source_id: &str) -> PathBuf {
        self.export_dir(source_id).join("sounds")
    }
    pub fn gltf_dir(&self, source_id: &str) -> PathBuf {
        self.export_dir(source_id).join("gltf")
    }
    pub fn textures_dir(&self, source_id: &str) -> PathBuf {
        self.export_dir(source_id).join("textures")
    }
    pub fn gma_path(&self, source_id: &str) -> PathBuf {
        self.export_dir(source_id).join(format!("omni_{source_id}.gma"))
    }

    /// Every game's addon that exists (the sandbox mounts them to preview converted materials).
    pub fn addon_dirs(&self) -> Vec<PathBuf> {
        files::children(&self.exports())
            .into_iter()
            .map(|d| d.join("garrysmod-addon"))
            .filter(|d| d.is_dir())
            .collect()
    }

    /// `<namespace>/<game>`: where a game's models and materials live in the addon (`models/` and `materials/`).
    pub fn ns(&self, source_id: &str) -> String {
        format!("{}/{}", self.namespace, source_id)
    }

    // ----------------------------------------------------------------------------------- locations
    /// Apply the `paths` of the settings (empty value = automatic).
    pub fn refresh(&mut self, paths: &Value) {
        let get = |k: &str| {
            paths
                .get(k)
                .and_then(Value::as_str)
                .filter(|v| !v.is_empty())
                .map(PathBuf::from)
        };
        self.exports_override = get("exports");
        self.gmod = get("gmod").unwrap_or_else(find_gmod);
        self.studiomdl = find_studiomdl(
            &self.tools(),
            paths.get("studiomdl").and_then(Value::as_str).unwrap_or_default(),
        );
        self.game = get("game");
    }
}

static CONFIG: RwLock<Option<Arc<Config>>> = RwLock::new(None);

/// The configuration of this process (a snapshot: a change made later does not affect a running conversion).
pub fn get() -> Arc<Config> {
    if let Some(c) = CONFIG.read().as_ref() {
        return c.clone();
    }
    let mut w = CONFIG.write();
    w.get_or_insert_with(|| {
        let mut c = Config::at(&resolve_home());
        if let Some(ws) = env_path("OMNI_WORKSPACE") {
            c.studiomdl = find_studiomdl(&ws.join("tools"), "");
            c.workspace = ws;
        }
        Arc::new(c)
    })
    .clone()
}

pub fn update(f: impl FnOnce(&mut Config)) {
    let mut c = (*get()).clone();
    f(&mut c);
    *CONFIG.write() = Some(Arc::new(c));
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn namespaces_are_safe_paths() {
        for (given, want) in [
            ("", "omni"),
            ("Wissem/Omni", "wissem/omni"),
            (r"import\\mes modèles", "import/mes_mod_les"),
            ("../..//x", "x"),
            ("_a_ b!", "a__b"),
        ] {
            assert_eq!(clean_namespace(given), want, "{given}");
        }
    }
}
