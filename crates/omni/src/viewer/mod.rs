//! The model viewer: browse and inspect compiled Source models (.mdl/.vvd/.vtx/.phy) with their .vmt/.vtf.
//!
//! It reads a *root*: the Garry's Mod addon omni writes, or any folder, model or `.gma` archive the user opens, which is
//! only read. What it shows is rebuilt from the compiled files, not from the game's data, so it is what Garry's Mod will
//! load.

use std::path::{Path, PathBuf};

use anyhow::{bail, Result};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::targets::source::gma;
use crate::text::sha1_tag;
use crate::{config, files};

pub mod animation;
pub mod compiled;
pub mod describe;
pub mod index;
pub mod scene;

/// The viewer opened without a game: only what the user adds.
pub const VIEW: &str = "view";

/// A folder of models.
#[derive(Clone, Debug)]
pub struct Root {
    /// Empty for the addon omni writes.
    pub id: String,
    pub path: PathBuf,
    pub label: String,
    /// Added by the user.
    pub external: bool,
}

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
#[serde(default)]
struct Stored {
    id: String,
    path: String,
    label: String,
}

fn roots_file() -> PathBuf {
    config::get().config_dir().join("viewer_roots.json")
}

fn stored() -> Vec<Stored> {
    let rows = files::read_json(&roots_file()).and_then(|v| serde_json::from_value(v).ok());
    rows.unwrap_or_default()
}

/// The folders the user added.
pub fn added() -> Vec<Root> {
    let root = |r: Stored| {
        let path = PathBuf::from(&r.path);
        let label = if r.label.is_empty() {
            files::file_name(&path)
        } else {
            r.label
        };
        Root {
            id: r.id,
            path,
            label,
            external: true,
        }
    };
    stored().into_iter().map(root).collect()
}

/// Remember a folder; returns its id.
pub fn add(path: &Path, label: &str) -> Result<String> {
    let path = files::resolve(path).display().to_string();
    let id = sha1_tag(&path.to_lowercase(), 10);
    let mut rows = stored();
    if rows.iter().all(|r| r.id != id) {
        rows.push(Stored {
            id: id.clone(),
            path,
            label: label.into(),
        });
        files::write_json(&roots_file(), &rows)?;
    }
    Ok(id)
}

pub fn remove(id: &str) -> Result<()> {
    let mut rows = stored();
    rows.retain(|r| r.id != id);
    Ok(files::write_json(&roots_file(), &rows)?)
}

/// What the viewer opens for a path.
#[derive(Debug, PartialEq)]
pub struct Target {
    pub root: PathBuf,
    /// The model to select, relative to the root.
    pub model: String,
    pub label: String,
}

/// A `.mdl` opens the addon it belongs to (the folder above its `models/`), a `.gma` is unpacked once into the cache.
pub fn open(path: &Path) -> Result<Target> {
    let path = files::resolve(path);
    let ext = files::ext(&path);
    let parent = path.parent().unwrap_or(&path).to_path_buf();
    if path.is_dir() {
        return Ok(Target {
            label: files::file_name(&path),
            root: path,
            model: String::new(),
        });
    }
    if ext == ".mdl" {
        let root = parent
            .ancestors()
            .find(|d| files::file_name(d).eq_ignore_ascii_case("models"))
            .and_then(Path::parent)
            .unwrap_or(&parent);
        return Ok(Target {
            root: root.into(),
            model: files::rel(&path, root),
            label: files::file_name(root),
        });
    }
    if ext == ".gma" || ext == ".bin" {
        let stamp = format!(
            "{}|{}|{}",
            path.display(),
            files::size(&path),
            files::mtime_ns(&path) / 1_000_000_000
        );
        let key = sha1_tag(&stamp.to_lowercase(), 12);
        let cache = config::get().cache().join("gma");
        let dest = cache.join(&key);
        let mut archive = path.clone();
        if gma::is_legacy(&path) {
            // an old Workshop item: the .gma compressed with LZMA
            archive = cache.join(format!("{key}.gma"));
            if !archive.is_file() {
                gma::unpack_legacy(&path, &archive)?;
            }
        }
        let index = gma::read_index(&archive)?;
        if !dest.is_dir() {
            gma::extract(&archive, &dest)?;
        }
        let name = if ext == ".bin" {
            files::file_name(&parent)
        } else {
            files::stem(&path)
        };
        return Ok(Target {
            root: dest,
            model: String::new(),
            label: format!("{} (.gma)", gma::title(&index, &name)),
        });
    }
    bail!("Ouvre un dossier, un fichier .mdl ou une archive .gma")
}

/// The title stored in a .gma (compressed old items keep `fallback`: they would need unpacking).
fn gma_title(path: &Path, fallback: &str) -> String {
    let index = (files::ext(path) == ".gma")
        .then(|| gma::read_index(path).ok())
        .flatten();
    index.map_or_else(|| fallback.into(), |g| gma::title(&g, fallback))
}

/// The addons Garry's Mod loads: the folders and `.gma` of `garrysmod/addons`, and the Workshop downloads.
pub fn installed(gmod: &Path) -> Vec<Value> {
    let row = |label: String, path: &Path, kind: &str| json!({"label": label, "path": path.display().to_string(), "kind": kind});
    let mut out = Vec::new();
    let mut addons = files::children(&gmod.join("garrysmod").join("addons"));
    addons.sort_by_key(|p| files::file_name(p).to_lowercase());
    for e in addons {
        if e.join("models").is_dir() {
            out.push(row(files::file_name(&e), &e, "folder"));
        } else if files::ext(&e) == ".gma" && e.is_file() {
            out.push(row(gma_title(&e, &files::stem(&e)), &e, "gma"));
        }
    }
    let workshop = gmod
        .ancestors()
        .nth(2)
        .map(|s| s.join("workshop").join("content").join("4000"));
    for d in workshop.iter().flat_map(|w| files::children(w)) {
        let inside = files::children(&d);
        let item = [".gma", ".bin"]
            .iter()
            .find_map(|x| inside.iter().find(|f| files::ext(f) == *x));
        if let Some(f) = item {
            out.push(row(
                gma_title(f, &format!("Workshop {}", files::file_name(&d))),
                f,
                "workshop",
            ));
        }
    }
    out
}

/// The compiled strips of a model, whatever the renderer they were made for.
pub fn find_vtx(stem: &Path) -> Option<PathBuf> {
    VTX.iter().map(|e| files::with_suffix(stem, e)).find(|f| f.is_file())
}
pub(crate) const VTX: [&str; 3] = [".dx90.vtx", ".dx80.vtx", ".sw.vtx"];

/// Folder whose `materials/` serves a model: the closest parent that is an addon (it has `models/` and `materials/`; a
/// game folder of the same name as `materials` inside `models/` is not one), else the closest parent with a `materials/`,
/// else the root itself.
pub fn asset_base(root: &Path, model: &str) -> PathBuf {
    let file = root.join(model);
    for need_models in [true, false] {
        let mut parents = file.ancestors().skip(1).take_while(|d| d.starts_with(root));
        let addon = |d: &&Path| d.join("materials").is_dir() && (!need_models || d.join("models").is_dir());
        if let Some(d) = parents.find(addon) {
            return d.into();
        }
    }
    root.into()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_model_opens_its_addon() {
        let d = tempfile::tempdir().unwrap();
        let root = files::resolve(d.path());
        let f = root.join("addon/models/props/a.mdl");
        files::write(&f, "x").unwrap();
        let t = open(&f).unwrap();
        assert_eq!(
            (t.root, t.model.as_str(), t.label.as_str()),
            (root.join("addon"), "models/props/a.mdl", "addon")
        );
        let lone = root.join("b.mdl");
        files::write(&lone, "x").unwrap();
        assert_eq!(open(&lone).unwrap().model, "b.mdl");
        assert_eq!(open(&root.join("addon")).unwrap().label, "addon");
        assert!(open(&root.join("b.txt")).is_err());
    }

    #[test]
    fn materials_come_from_the_closest_addon() {
        let d = tempfile::tempdir().unwrap();
        for p in ["a/models/materials/x.mdl", "a/materials/m.vmt", "materials/m.vmt"] {
            files::write(&d.path().join(p), "x").unwrap();
        }
        assert_eq!(asset_base(d.path(), "a/models/materials/x.mdl"), d.path().join("a"));
        assert_eq!(asset_base(d.path(), "c/x.mdl"), d.path());
    }
}
