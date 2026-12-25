//! Moving the Omni folder (workspace and exports) to another place, at the start of omni, before any file is open.
//!
//! Nothing is deleted or overwritten: an item whose destination already exists is reported and left in place, and a
//! folder is merged child by child. On one volume a move is a rename (instant, whatever the size).

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};

use crate::config::{self, Config};
use crate::{files, windows};

#[derive(Debug)]
pub struct Move {
    pub src: PathBuf,
    pub dst: PathBuf,
    pub note: String,
}

#[derive(Debug, Default)]
pub struct Report {
    pub moved: Vec<Move>,
    pub skipped: Vec<Move>,
    pub errors: Vec<Move>,
    pub relinked: Vec<String>,
}

impl Report {
    pub fn summary(&self) -> String {
        format!(
            "{} moved, {} left in place, {} failed",
            self.moved.len(),
            self.skipped.len(),
            self.errors.len()
        )
    }

    fn step(&mut self, src: &Path, dst: &Path) {
        let line = |note: String| Move {
            src: src.into(),
            dst: dst.into(),
            note,
        };
        if src.symlink_metadata().is_err() {
            return;
        }
        if !dst.exists() {
            match transfer(src, dst) {
                Ok(()) => self.moved.push(line(String::new())),
                Err(e) => self.errors.push(line(e.to_string())),
            }
        } else if src.is_dir() && dst.is_dir() {
            for c in files::children(src) {
                self.step(&c, &dst.join(files::file_name(&c)));
            }
            let _ = std::fs::remove_dir(src); // empty now (a folder that still holds something stays)
        } else {
            self.skipped.push(line("destination exists".into()));
        }
    }
}

/// A rename, or a copy then a removal between two volumes.
fn transfer(src: &Path, dst: &Path) -> std::io::Result<()> {
    if let Some(d) = dst.parent() {
        std::fs::create_dir_all(d)?;
    }
    if std::fs::rename(src, dst).is_ok() {
        return Ok(());
    }
    copy(src, dst)?;
    if src.is_dir() {
        std::fs::remove_dir_all(src)
    } else {
        std::fs::remove_file(src)
    }
}

fn copy(src: &Path, dst: &Path) -> std::io::Result<()> {
    if !src.is_dir() {
        return std::fs::copy(src, dst).map(|_| ());
    }
    std::fs::create_dir_all(dst)?;
    for e in std::fs::read_dir(src)? {
        let p = e?.path();
        copy(&p, &dst.join(files::file_name(&p)))?;
    }
    Ok(())
}

/// Garry's Mod links each addon with a junction: point the ones omni made to the addon's new place.
fn relink(c: &Config, source_id: &str, addon: &Path, rep: &mut Report) {
    let link = c
        .gmod
        .join("garrysmod")
        .join("addons")
        .join(format!("omni_{source_id}"));
    if !addon.is_dir() || !windows::is_link(&link) {
        return;
    }
    match windows::remove_junction(&link)
        .map_err(anyhow::Error::from)
        .and_then(|_| windows::make_junction(&link, addon))
    {
        Ok(()) => rep.relinked.push(format!("{} -> {}", link.display(), addon.display())),
        Err(e) => rep.errors.push(Move {
            src: link,
            dst: addon.into(),
            note: format!("relink failed: {e}"),
        }),
    }
}

/// Move the Omni folder of `c` to `home` and remember it.
pub fn relocate(c: &Config, home: &Path) -> Result<Report> {
    let cur = c.home();
    let same = |a: &Path, b: &Path| match (a.canonicalize(), b.canonicalize()) {
        (Ok(a), Ok(b)) => a == b,
        _ => a == b,
    };
    let mut rep = Report::default();
    if same(home, &cur) {
        return Ok(rep);
    }
    if !files::children(home).is_empty() {
        bail!("{} n’est pas vide", home.display());
    }
    let addons: Vec<String> = files::children(&c.exports())
        .iter()
        .filter(|d| d.join("garrysmod-addon").is_dir())
        .map(|d| files::file_name(d))
        .collect();
    if !addons.is_empty() && windows::gmod_running() {
        bail!("Garry's Mod est ouvert : ferme-le avant de déplacer les addons.");
    }
    rep.step(&c.workspace, &home.join("workspace"));
    let along = c.exports() == cur.join("exports"); // an exports folder set apart stays where the user put it
    if along {
        rep.step(&c.exports(), &home.join("exports"));
    }
    config::store_home(Some(home))?;
    if along {
        for id in &addons {
            let addon = home.join("exports").join(id).join("garrysmod-addon");
            relink(c, id, &addon, &mut rep);
        }
    }
    Ok(rep)
}

/// At start: carry out the move of the Omni folder that was asked for while omni was running.
pub fn finish_pending() -> Result<Option<Report>> {
    let Some(target) = config::pending_home() else {
        return Ok(None);
    };
    match relocate(&config::get(), &target) {
        Ok(r) => {
            config::update(|c| c.workspace = target.join("workspace"));
            Ok(Some(r))
        }
        Err(e) => {
            config::cancel_home_request()?; // not retried on every start; the reason is in the log
            Err(e)
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_merge_never_overwrites() {
        let d = tempfile::tempdir().unwrap();
        let (a, b) = (d.path().join("a"), d.path().join("b"));
        for f in [a.join("x/1"), a.join("x/2"), b.join("x/1")] {
            files::write(&f, f.display().to_string()).unwrap();
        }
        let mut r = Report::default();
        r.step(&a, &b);
        assert_eq!((r.moved.len(), r.skipped.len(), r.errors.len()), (1, 1, 0));
        assert!(b.join("x/2").exists() && a.join("x/1").exists() && !a.join("x/2").exists());
        let kept = std::fs::read_to_string(b.join("x/1")).unwrap();
        assert_eq!(kept, b.join("x/1").display().to_string());
    }

    #[test]
    fn a_folder_that_holds_something_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let c = Config::at(&d.path().join("Omni"));
        files::write(&d.path().join("Full/x"), "").unwrap();
        let e = relocate(&c, &d.path().join("Full")).unwrap_err();
        assert!(e.to_string().contains("pas vide"));
        assert!(relocate(&c, &c.home()).unwrap().moved.is_empty());
    }
}
