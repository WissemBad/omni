//! Garry's Mod's own animation models (`m_anm`, `f_anm`, `z_anm`): player models include them (`$includemodel`) and play
//! their sequences. They live inside `garrysmod_dir.vpk`; the few files that matter are extracted once into the cache.

use std::path::{Path, PathBuf};

use anyhow::Result;
use serde_json::json;

use super::vpk;
use crate::{config, files};

const MODELS: [&str; 3] = ["m_anm", "f_anm", "z_anm"];

/// Extract the animation models of the game into the cache (once per version of the VPK), and return their folder.
/// `None` without Garry's Mod.
pub fn ensure() -> Option<PathBuf> {
    let cfg = config::get();
    let src = cfg.gmod.join("garrysmod").join("garrysmod_dir.vpk");
    if !src.is_file() {
        return None;
    }
    let dir = cfg.cache().join("gmod_anims");
    let sig = json!({"size": files::size(&src), "mtime": files::mtime_ns(&src), "v": 1});
    let marker = dir.join("sig.json");
    let there = MODELS.iter().all(|m| dir.join(format!("{m}.mdl")).is_file());
    if there && files::read_json(&marker).is_some_and(|s| s == sig) {
        return Some(dir);
    }
    let names: Vec<String> = MODELS
        .iter()
        .flat_map(|m| [".mdl", ".ani"].map(|e| format!("models/{m}{e}")))
        .collect();
    let run = || -> Result<()> {
        for (name, content) in names.iter().zip(vpk::read(&src, &names)?) {
            let out = dir.join(&name["models/".len()..]);
            match content {
                Some(c) => files::write(&out, c)?,
                None => files::remove_file(&out)?,
            }
        }
        files::write(&marker, sig.to_string())?;
        Ok(())
    };
    if let Err(e) = run() {
        log::warn!(target: "omni.gmodanim", "{}: {e:#}", src.display());
        return None;
    }
    Some(dir)
}

/// (.mdl, .ani) of an included model by the name its includer gives (`m_anm.mdl`, `models/m_anm.mdl`): the addon's own
/// copy first, else the extracted one of Garry's Mod.
pub fn load(name: &str, addon: Option<&Path>) -> Option<(Vec<u8>, Option<Vec<u8>>)> {
    let rel = name.replace('\\', "/");
    let rel = rel.trim_start_matches('/');
    let rel = rel.strip_prefix("models/").unwrap_or(rel);
    let stem = rel.strip_suffix(".mdl").unwrap_or(rel);
    if stem.split('/').any(|p| p == ".." || p.contains(':')) {
        return None;
    }
    let read = |dir: &Path, stem: &str| {
        let mdl = std::fs::read(dir.join(format!("{stem}.mdl"))).ok()?;
        Some((mdl, std::fs::read(dir.join(format!("{stem}.ani"))).ok()))
    };
    if let Some(found) = addon.and_then(|a| read(&a.join("models"), stem)) {
        return Some(found);
    }
    let leaf = stem.rsplit('/').next().unwrap_or(stem);
    if !MODELS.contains(&leaf) {
        return None;
    }
    read(&ensure()?, leaf)
}
