//! The game library: give omni a game folder, it works out which game and engine it is.
//!
//! [`identify`] looks at what is inside (Glacier `Runtime/chunk*.rpkg`, Unreal `<Project>/Content/Paks` with
//! `.pak`/`.utoc` and a `*-Shipping.exe`) and returns what omni needs to know: engine, profile (the converter variant),
//! title and the capabilities its source offers. The library (`<workspace>/config/games.json`) lists the games the user
//! added; [`scan_steam`] offers the ones installed in the Steam libraries.

use std::io::Read;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use anyhow::{anyhow, bail, Result};
use parking_lot::Mutex;
use regex::bytes::Regex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Map, Value};

use crate::progress::Task;
use crate::sources::{glacier, unreal};
use crate::{config, files, setup, windows};

/// The game omni is set up with by its first-run wizard.
pub const BUILTIN: &str = "007fl";
const CAPABILITIES: [&str; 4] = ["props", "characters", "textures", "sounds"];

/// A library entry, as stored in `games.json` (unknown fields are kept).
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Game {
    pub profile: String,
    pub title: String,
    /// Folder of the game.
    pub root: String,
    /// Unreal: project folder, containers, executable and engine version.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub project: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paks: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub iostore: Option<bool>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub exe: Option<String>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub version: Option<String>,
    pub engine: String,
    pub capabilities: Vec<String>,
    pub supported: bool,
    pub id: String,
    /// Why the game is not supported.
    #[serde(skip_serializing_if = "Option::is_none")]
    pub reason: Option<String>,
    #[serde(flatten)]
    pub extra: Map<String, Value>,
}

fn slug(text: &str) -> String {
    let mut out = String::new();
    for c in text.to_lowercase().chars() {
        if c.is_ascii_lowercase() || c.is_ascii_digit() {
            out.push(c);
        } else if !out.ends_with('-') {
            out.push('-');
        }
    }
    let t = out.trim_matches('-');
    if t.is_empty() { "game" } else { t }.into()
}

fn exes(dir: &Path, suffix: &str) -> Vec<PathBuf> {
    files::children(dir)
        .into_iter()
        .filter(|p| files::file_name(p).to_lowercase().ends_with(suffix))
        .collect()
}

fn glacier_game(folder: &Path) -> Option<Game> {
    setup::game_packages(folder)?;
    let mut probe = files::file_name(folder);
    for p in folder
        .parent()
        .iter()
        .map(|p| p.to_path_buf())
        .chain(exes(&folder.join("Retail"), ".exe"))
    {
        probe += " ";
        probe += &files::file_name(&p);
    }
    let probe = probe.to_lowercase();
    let (profile, title) = if probe.contains("007") || probe.replace(' ', "").contains("firstlight") {
        (BUILTIN, "007 First Light")
    } else if probe.contains("hitman") {
        ("hitman3", "HITMAN World of Assassination")
    } else {
        return None;
    };
    Some(Game {
        id: profile.into(),
        profile: profile.into(),
        title: title.into(),
        root: folder.display().to_string(),
        engine: "glacier".into(),
        ..Default::default()
    })
}

/// `5.1` from the `++UE5+Release-5.1` string compiled into every Unreal executable.
fn unreal_version(exe: &Path) -> String {
    static R: OnceLock<Regex> = OnceLock::new();
    let r = R.get_or_init(|| Regex::new(r"\+\+UE[45]\+Release-([45]\.\d+)").expect("valid pattern"));
    let find = |d: &[u8]| r.captures(d).map(|m| String::from_utf8_lossy(&m[1]).into_owned());
    let Ok(mut f) = std::fs::File::open(exe) else {
        return String::new();
    };
    let mut data: Vec<u8> = Vec::new();
    loop {
        let start = data.len();
        if !matches!(f.by_ref().take(8 << 20).read_to_end(&mut data), Ok(n) if n > 0) {
            return String::new();
        }
        if let Some(v) = find(&data) {
            return v;
        }
        // UTF-16 strings (UE4 builds)
        let narrow: Vec<u8> = data.iter().copied().filter(|b| *b != 0).collect();
        if let Some(v) = find(&narrow) {
            return v;
        }
        let keep = (data.len() - start).min(96);
        data.drain(..data.len() - keep);
    }
}

/// The game's name in its Steam manifest (`appmanifest_*.acf` whose installdir is `folder`).
fn steam_title(folder: &Path) -> Option<String> {
    let apps = folder.parent()?.parent()?;
    let dir = files::file_name(folder).to_lowercase();
    windows::steam_manifests(apps)
        .into_iter()
        .find(|(n, d)| !n.is_empty() && d.to_lowercase() == dir)
        .map(|(n, _)| n)
}

/// "BronzebeardsTavern" -> "Bronzebeards Tavern".
fn pretty(name: &str) -> String {
    let mut out = String::new();
    let mut lower = false;
    for c in name.chars() {
        if lower && c.is_ascii_uppercase() {
            out.push(' ');
        }
        lower = c.is_ascii_lowercase();
        out.push(if c == '_' { ' ' } else { c });
    }
    out.trim().into()
}

fn find_exe(dir: &Path, depth: usize) -> Option<PathBuf> {
    let found = exes(dir, "-shipping.exe");
    if let Some(p) = found.into_iter().next() {
        return Some(p);
    }
    if depth == 0 {
        return None;
    }
    files::children(dir)
        .into_iter()
        .filter(|d| d.is_dir())
        .find_map(|d| find_exe(&d, depth - 1))
}

fn unreal_game(folder: &Path) -> Option<Game> {
    let dirs = files::children(folder).into_iter().filter(|p| p.is_dir()).take(20);
    for project in std::iter::once(folder.to_path_buf()).chain(dirs) {
        let paks = project.join("Content").join("Paks");
        let kinds: Vec<String> = files::children(&paks).iter().map(|p| files::ext(p)).collect();
        if !kinds.iter().any(|e| e == ".pak" || e == ".utoc") {
            continue;
        }
        let exe = find_exe(&project.join("Binaries").join("Win64"), 0).or_else(|| find_exe(folder, 6));
        let name = files::file_name(&project);
        let iostore = kinds.iter().any(|e| e == ".utoc");
        let version = exe.as_deref().map(unreal_version).unwrap_or_default();
        let mut why = Vec::new();
        if !iostore {
            why.push("conteneurs .pak seuls (UE4) : non pris en charge".to_string());
        }
        if exe.is_none() {
            why.push("exécutable *-Shipping.exe introuvable".into());
        }
        if !version.starts_with('5') {
            let v = if version.is_empty() { "inconnue" } else { &version };
            why.push(format!("version du moteur {v} (UE5 requis)"));
        }
        return Some(Game {
            id: format!("ue-{}", slug(&name)),
            profile: "unreal".into(),
            title: steam_title(folder).unwrap_or_else(|| pretty(&name)),
            root: folder.display().to_string(),
            project: Some(name),
            paks: Some(paks.display().to_string()),
            iostore: Some(iostore),
            exe: Some(exe.map(|e| e.display().to_string()).unwrap_or_default()),
            version: Some(version),
            engine: "unreal".into(),
            reason: (!why.is_empty()).then(|| why.join(" ; ")),
            ..Default::default()
        });
    }
    None
}

/// What game `folder` holds, or None when omni does not recognise it.
pub fn identify(folder: &Path) -> Option<Game> {
    if !folder.is_dir() {
        return None;
    }
    let mut g = glacier_game(folder).or_else(|| unreal_game(folder))?;
    g.capabilities = CAPABILITIES.map(String::from).to_vec();
    g.supported = g.reason.is_none();
    Some(g)
}

// ------------------------------------------------------------------------------------------------ library
static LIBRARY: Mutex<()> = Mutex::new(());

pub fn read(file: &Path) -> Vec<Game> {
    let Some(Value::Array(a)) = files::read_json(file) else {
        return Vec::new();
    };
    a.into_iter()
        .filter_map(|g| serde_json::from_value::<Game>(g).ok())
        .filter(|g| !g.id.is_empty())
        .collect()
}

pub fn load() -> Vec<Game> {
    read(&config::get().games_file())
}

fn save(games: &[Game]) -> std::io::Result<()> {
    files::write_json(&config::get().games_file(), &games)
}

/// Add (or refresh) the game in `folder`; an error when it is not a game omni knows.
pub fn add(folder: &Path) -> Result<Game> {
    let Some(g) = identify(folder) else {
        bail!(
            "Ce dossier ne contient pas de jeu reconnu (Glacier : Runtime\\chunk0.rpkg ; Unreal : <Projet>\\Content\\Paks)."
        );
    };
    let _one = LIBRARY.lock();
    let mut games = load();
    games.retain(|x| x.id != g.id);
    games.push(g.clone());
    games.sort_by_key(|g| g.title.to_lowercase());
    save(&games)?;
    Ok(g)
}

pub fn remove(id: &str) -> Result<bool> {
    let _one = LIBRARY.lock();
    let mut games = load();
    let n = games.len();
    games.retain(|g| g.id != id);
    save(&games)?;
    Ok(games.len() != n)
}

pub fn get(id: &str) -> Option<Game> {
    load().into_iter().find(|g| g.id == id)
}

/// Games of the Steam libraries that omni recognises and that are not in the library yet.
pub fn scan_steam() -> Vec<Game> {
    let have = load();
    config::steam_common()
        .iter()
        .flat_map(|c| files::children(c))
        .filter_map(|d| identify(&d))
        .filter(|g| !have.iter().any(|h| h.id == g.id))
        .collect()
}

/// The game omni was set up with (settings or Steam) is in the library from the first launch.
pub fn ensure_defaults() {
    if get(BUILTIN).is_some() {
        return;
    }
    if let Some(Err(e)) = setup::game_folder().map(|f| add(&f)) {
        log::debug!("default game not added: {e}");
    }
}

// ------------------------------------------------------------------------------------------------ preparation
/// Preparation of a library game: its steps and whether it is ready to browse and convert. 007 First Light (built-in)
/// answers with its first-run setup.
pub fn status(id: &str) -> Value {
    if id == BUILTIN {
        return json!({"steps": [], "ready": setup::status()["ready"], "updated": false, "builtin": true});
    }
    let no = |why: &str| json!({"steps": [], "ready": false, "updated": false, "reason": why});
    let Some(g) = get(id).filter(|g| g.supported) else {
        let g = get(id);
        return no(g.and_then(|g| g.reason).as_deref().unwrap_or("jeu non pris en charge"));
    };
    let mut st = match g.profile.as_str() {
        "unreal" => unreal::prepare::status(&g),
        "hitman3" => glacier::hitman_prepare::status(&g),
        _ => return no("jeu non pris en charge"),
    };
    let tool = setup::ok(&setup::studiomdl_ok()); // shared by every game: fetched by the first preparation
    if let Some(steps) = st["steps"].as_array_mut() {
        steps.push(json!({"key": "studiomdl", "label": "Compilateur de modèles (StudioMDL-CE)", "ok": tool}));
    }
    st["ready"] = (st["ready"] == true && tool).into();
    st
}

/// Everything a game needs, from its folder only: the engine's own steps, then the shared tools (model compiler) when
/// they are missing.
pub fn prepare(id: &str, task: &Task) -> Result<Value> {
    let g = get(id).ok_or_else(|| anyhow!("jeu inconnu : {id}"))?;
    if !g.supported {
        bail!(g
            .reason
            .unwrap_or_else(|| "ce jeu n’est pas encore pris en charge".into()));
    }
    let out = match g.profile.as_str() {
        "unreal" => unreal::prepare::run(&g, task)?,
        "hitman3" => glacier::hitman_prepare::run(&g, task)?,
        _ => bail!("ce jeu n’est pas encore pris en charge"),
    };
    if !setup::ok(&setup::studiomdl_ok()) {
        (task.say)("Compilateur de modèles (StudioMDL-CE)…");
        let quiet = Task {
            count: &|_, _| {},
            ..task.clone()
        };
        setup::fetch_studiomdl(&quiet)?;
    }
    if !setup::ok(&setup::gmod_ok()) {
        (task.say)("Garry’s Mod introuvable : la conversion fonctionne, l’addon sera lié une fois GMod installé");
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn touch(p: PathBuf, body: &[u8]) {
        files::write(&p, body).unwrap();
    }

    #[test]
    fn glacier_games_are_told_apart() {
        let d = tempfile::tempdir().unwrap();
        let (bond, hm) = (d.path().join("007 First Light"), d.path().join("HITMAN 3"));
        touch(bond.join("Runtime/chunk0.rpkg"), b"x");
        touch(hm.join("Runtime/chunk0.rpkg"), b"x");
        touch(hm.join("Retail/HITMAN3.exe"), b"x");
        assert_eq!(identify(&bond).unwrap().id, "007fl");
        let g = identify(&hm).unwrap();
        assert_eq!(
            (g.id.as_str(), g.engine.as_str(), g.supported),
            ("hitman3", "glacier", true)
        );
        assert_eq!(g.capabilities, CAPABILITIES);
        assert!(identify(d.path()).is_none());
        assert!(identify(&d.path().join("missing")).is_none());
    }

    fn unreal(project: &str, pak: &str, version: &[u8]) -> (tempfile::TempDir, Game) {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("Some Game").join(project);
        touch(p.join("Content/Paks").join(pak), b"x");
        let exe = [b"MZ\0\0".as_slice(), version, b"\0\0"].concat();
        touch(p.join("Binaries/Win64/Game-Win64-Shipping.exe"), &exe);
        let g = identify(&d.path().join("Some Game")).unwrap();
        (d, g)
    }

    #[test]
    fn unreal_projects_are_found_with_their_version() {
        let (_d, g) = unreal("BronzebeardsTavern", "a-Windows.utoc", b"++UE5+Release-5.1");
        assert_eq!(
            (g.id.as_str(), g.title.as_str()),
            ("ue-bronzebeardstavern", "Bronzebeards Tavern")
        );
        assert_eq!(
            (g.version.as_deref(), g.iostore, g.supported),
            (Some("5.1"), Some(true), true)
        );
        let wide: Vec<u8> = b"++UE5+Release-5.4".iter().flat_map(|b| [*b, 0]).collect();
        assert_eq!(unreal("X", "a.utoc", &wide).1.version.as_deref(), Some("5.4"));
    }

    #[test]
    fn unreal_4_is_not_supported() {
        let (_d, g) = unreal("OldGame", "a.pak", b"++UE4+Release-4.27");
        assert!(!g.supported && g.reason.unwrap().contains("UE4"));
    }

    #[test]
    fn unknown_fields_of_the_library_are_kept() {
        let g: Game = serde_json::from_value(json!({"id": "a", "title": "A", "aes_key": "0x1"})).unwrap();
        assert_eq!(serde_json::to_value(&g).unwrap()["aes_key"], "0x1");
    }
}
