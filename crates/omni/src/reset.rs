//! The two resets: the data omni derived or wrote (exports, conversions, caches, catalogs), and the settings.
//!
//! Neither touches the other, nor what the user has to give again by hand: the library of games, the downloaded tools
//! and the names of the resources stay, so a reset never asks for a download or a game folder again. Only files omni
//! made are removed; the addon folder keeps existing (Garry's Mod's link to it stays valid) but ends up empty.

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};

use serde_json::{json, Value};

use crate::config::{self, Config};
use crate::progress::{Cancel, Count};
use crate::{files, games, settings, windows};

const WORKSPACE_DIRS: [&str; 5] = ["cache", "preview", "sandbox", "reports", "updates"];
const GAME_FILES: [&str; 7] = [
    "catalog.sqlite",
    "catalog.sqlite-wal",
    "catalog.sqlite-shm",
    "textures.sqlite",
    "textures.sqlite-wal",
    "textures.sqlite-shm",
    "characters.json",
];

/// Games omni knows: the library, the built-in 007 and those it keeps a workspace folder for.
fn game_ids(c: &Config) -> BTreeSet<String> {
    let mut ids = BTreeSet::from([games::BUILTIN.to_string()]);
    ids.extend(games::read(&c.games_file()).into_iter().map(|g| g.id));
    let dirs = files::children(&c.workspace.join("games"));
    ids.extend(dirs.iter().filter(|d| d.is_dir()).map(|d| files::file_name(d)));
    ids
}

/// What omni writes in a game's export folder, and nothing else: the exports folder can be a folder the user shares
/// with other files (setting `paths.exports`), so an entry omni does not name is never removed.
fn export_targets(c: &Config, game: &str) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let addon = c.export_dir(game).join("garrysmod-addon");
    if addon.is_dir() && !windows::is_link(&addon) {
        // the addon folder stays (the link Garry's Mod follows keeps working): its content goes
        out.extend(files::children(&addon));
    }
    out.extend([
        c.gltf_dir(game),
        c.sounds_dir(game),
        c.textures_dir(game),
        c.export_dir(game).join("blend"), // written by omni 1.x
        c.gma_path(game),
    ]);
    out
}

/// What a data reset removes (only what exists).
pub fn data_targets(c: &Config, exports: bool) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = WORKSPACE_DIRS.iter().map(|d| c.workspace.join(d)).collect();
    for g in files::children(&c.workspace.join("games")) {
        out.extend(GAME_FILES.iter().map(|n| g.join(n)));
    }
    if exports && c.exports().is_dir() {
        for g in game_ids(c) {
            out.extend(export_targets(c, &g));
        }
    }
    out.retain(|p| p.symlink_metadata().is_ok());
    out
}

/// Removes as much as it can; the first error, if any.
fn remove(p: &Path) -> std::io::Result<()> {
    if windows::is_link(p) {
        return std::fs::remove_file(p).or_else(|_| std::fs::remove_dir(p));
    }
    if !p.is_dir() {
        return std::fs::remove_file(p);
    }
    let mut first = Ok(());
    for c in files::children(p) {
        let r = remove(&c);
        if first.is_ok() {
            first = r.map_err(|e| std::io::Error::new(e.kind(), format!("{}: {e}", c.display())));
        }
    }
    first?;
    std::fs::remove_dir(p)
}

/// Remove the exports (unless `exports` is false), the conversions and the caches. A file that cannot go (Garry's Mod
/// keeps it open) is reported, the rest still goes.
pub fn reset_data(c: &Config, exports: bool, count: Count, cancel: &Cancel) -> Value {
    let targets = data_targets(c, exports);
    let mut errors = Vec::new();
    let mut removed = 0;
    for (i, p) in targets.iter().enumerate() {
        if cancel.is_set() {
            break;
        }
        match remove(p) {
            Ok(()) => removed += 1,
            Err(e) => errors.push(format!("{}: {e}", p.display())),
        }
        count(i as u64 + 1, targets.len() as u64);
    }
    let failed = errors.len();
    errors.truncate(50);
    json!({"removed": removed, "errors": errors, "failed": failed})
}

/// Back to the default settings: `settings.json` plus the remembered window and viewer folders.
pub fn reset_settings() -> std::io::Result<()> {
    settings::reset()?;
    for name in ["window.json", "viewer_roots.json"] {
        files::remove_file(&config::get().config_dir().join(name))?;
    }
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    fn cfg(root: &Path) -> Config {
        Config::at(&root.join("Omni"))
    }
    fn touch(f: &Path) {
        files::write(f, "x").unwrap();
    }

    #[test]
    fn a_data_reset_keeps_settings_library_tools_and_names() {
        let d = tempfile::tempdir().unwrap();
        let c = cfg(d.path());
        let ws = &c.workspace;
        let keep = [
            "config/settings.json",
            "config/games.json",
            "tools/studiomdl-ce/x.exe",
            "names/names.sqlite",
            "games/g/state.json",
            "state/jobs.sqlite",
        ]
        .map(|p| ws.join(p));
        let made = [
            "cache/memo.sqlite",
            "preview/a.glb",
            "sandbox/modelsrc/m.smd",
            "reports/r.jsonl",
            "games/g/catalog.sqlite",
            "games/g/characters.json",
        ]
        .map(|p| ws.join(p));
        let exported = [
            c.addon_dir("g").join("models/a.mdl"),
            c.gltf_dir("g").join("a.glb"),
            c.sounds_dir("g").join("x.ogg"),
        ];
        keep.iter().chain(&made).chain(&exported).for_each(|f| touch(f));
        let (count, cancel) = (&|_, _| {}, Cancel::default());
        let r = reset_data(&c, false, count, &cancel);
        assert_eq!(r["failed"], 0);
        assert!(exported.iter().all(|f| f.exists()) && !made.iter().any(|f| f.exists()));
        reset_data(&c, true, count, &cancel);
        assert!(!exported.iter().any(|f| f.exists()) && c.addon_dir("g").is_dir());
        assert!(keep.iter().all(|f| f.exists()));
    }

    #[test]
    fn a_data_reset_leaves_what_omni_did_not_write() {
        let d = tempfile::tempdir().unwrap();
        let c = cfg(d.path());
        let mine = [
            c.exports().join("holiday/photo.jpg"),
            c.exports().join("hitman3/notes.txt"),
            c.exports().join("unknown/gltf/a.glb"),
        ];
        let own = c.export_dir("007fl").join("gltf/a.glb");
        mine.iter().chain([&own]).for_each(|f| touch(f));
        std::fs::create_dir_all(c.game_dir("hitman3")).unwrap();
        reset_data(&c, true, &|_, _| {}, &Cancel::default());
        assert!(mine.iter().all(|f| f.exists()) && !own.exists());
    }
}
