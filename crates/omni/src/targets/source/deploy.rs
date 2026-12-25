//! Link / unlink a staged addon into Garry's Mod, and build a `.gma`.

use std::path::{Path, PathBuf};
use std::process::Command;

use anyhow::{bail, Result};
use serde_json::json;

use super::gmod;
use crate::config::Config;
use crate::windows::{is_link, make_junction, quiet, remove_junction};

pub fn link_path(cfg: &Config, source_id: &str) -> PathBuf {
    cfg.gmod
        .join("garrysmod")
        .join("addons")
        .join(format!("omni_{source_id}"))
}

pub fn write_addon_json(addon: &Path, title: &str) -> Result<()> {
    let text = serde_json::to_string_pretty(&json!({
        "title": format!("omni - {title}"),
        "type": "model",
        "tags": ["fun", "roleplay"],
        "ignore": ["*.psd", "*.vcproj", "*.svn*"],
    }))?;
    crate::files::write(&addon.join("addon.json"), text)?;
    Ok(())
}

pub fn deploy(cfg: &Config, source_id: &str, title: &str) -> Result<String> {
    let addon = cfg.addon_dir(source_id);
    std::fs::create_dir_all(&addon)?;
    write_addon_json(&addon, title)?;
    gmod::ensure_spawn_script(&addon)?; // lets "Ouvrir dans GMod" spawn a model when the game starts
    let lp = link_path(cfg, source_id);
    if is_link(&lp) {
        return Ok(format!("already linked: {} -> {}", lp.display(), addon.display()));
    }
    if lp.exists() {
        bail!("{} exists and is not a link; refusing to touch it", lp.display());
    }
    make_junction(&lp, &addon)?;
    Ok(format!("linked {} -> {}", lp.display(), addon.display()))
}

pub fn undeploy(cfg: &Config, source_id: &str) -> Result<String> {
    let lp = link_path(cfg, source_id);
    if !is_link(&lp) {
        return Ok("nothing to unlink".into());
    }
    remove_junction(&lp)?;
    Ok(format!("unlinked {}", lp.display()))
}

/// The workshop archive, written by Garry's Mod's own tool.
pub fn build_gma(cfg: &Config, source_id: &str) -> Result<PathBuf> {
    let target = cfg.gma_path(source_id);
    if let Some(d) = target.parent() {
        std::fs::create_dir_all(d)?;
    }
    let gmad = cfg.gmod.join("bin").join("gmad.exe");
    if !gmad.is_file() {
        bail!("gmad.exe introuvable : {}", gmad.display());
    }
    let mut c = Command::new(gmad);
    c.args(["create", "-folder"])
        .arg(cfg.addon_dir(source_id))
        .arg("-out")
        .arg(&target);
    let r = quiet(&mut c).output()?;
    if !r.status.success() {
        bail!("{}", String::from_utf8_lossy(&[r.stdout, r.stderr].concat()));
    }
    Ok(target)
}

#[cfg(all(test, unix))]
mod tests {
    use super::*;

    #[test]
    fn link_and_unlink() {
        let d = tempfile::tempdir().unwrap();
        let mut cfg = Config::at(d.path());
        cfg.gmod = d.path().join("GarrysMod");
        assert!(deploy(&cfg, "x", "X").unwrap().starts_with("linked"));
        assert!(deploy(&cfg, "x", "X").unwrap().starts_with("already"));
        assert!(link_path(&cfg, "x").join("addon.json").is_file());
        assert!(undeploy(&cfg, "x").unwrap().starts_with("unlinked"));
        assert_eq!(undeploy(&cfg, "x").unwrap(), "nothing to unlink");
        std::fs::create_dir_all(link_path(&cfg, "x")).unwrap();
        assert!(deploy(&cfg, "x", "X").is_err());
        assert!(cfg.addon_dir("x").join("addon.json").is_file());
    }
}
