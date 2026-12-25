//! Opening an Unreal Engine 5 game with nothing but its folder.
//!
//! Everything else is fetched or derived here, once, and cached under `<workspace>/games/<game id>/`:
//!   * Oodle (`oo2core_9_win64.dll`, Epic's redistributable, SHA-256 pinned) into `<data>/tools/oodle`;
//!   * the property layouts ("mappings"), read statically from the game's shipping executable and cached with its size and
//!     date; a `.usmap` (local, else from the community archive) replaces it when the executable cannot be read;
//!   * the engine version, from the executable (`games::identify`).
//!
//! One [`Reader`] is kept per process and game (the containers' tables stay in memory, reads are thread-safe).

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;

use anyhow::{anyhow, bail, Context, Result};
use omni_formats::texture::mip_nbytes;
use omni_formats::unreal::props::{Ctx, Props, Value};
use omni_formats::unreal::reflect::{self, Schema};
use omni_formats::unreal::zen::{obj_kind, ObjKind, Package};
use omni_formats::unreal::{aes, assets, main_export, mesh, skel, Game as Containers};
use parking_lot::Mutex;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value as Json};

use crate::games::Game;
use crate::progress::{quiet, Task};
use crate::{config, files, setup};

const OODLE_URL: &str = "https://github.com/WorkingRobot/OodleUE/raw/5e38cb6c99c588b51cde0cae4a6420d6bc865605/Engine/Source/Programs/Shared/EpicGames.Oodle/Sdk/2.9.10/win/redist/oo2core_9_win64.dll";
const OODLE_SHA256: &str = "6f5d41a7892ea6b2db420f2458dad2f84a63901c9a93ce9497337b16c195f457";
/// Community `.usmap` files: TheNaeem/Unreal-Mappings-Archive at one commit, every file with its SHA-256.
const ARCHIVE: &str = include_str!("../../../assets/unreal-mappings.json");
/// Fewer structures than this read from the executable: the extraction is not trusted.
const MIN_STRUCTS: usize = 200;
/// Flag of a class default object, which is no asset.
const DEFAULT_OBJECT: u32 = 0x10;

static OPEN: Mutex<Option<HashMap<String, Arc<Reader>>>> = Mutex::new(None);

// --------------------------------------------------------------------------------------------------------- setup
pub fn oodle_path() -> PathBuf {
    config::get().tools().join("oodle").join("oo2core_9_win64.dll")
}

/// Epic's decompressor, downloaded (and checked) the first time a game needs it.
pub fn ensure_oodle(task: &Task) -> Result<()> {
    if !cfg!(windows) {
        return Ok(()); // only the Windows library is published; games packed without Oodle still open
    }
    let p = oodle_path();
    if !p.is_file() {
        (task.say)("téléchargement d’Oodle (oo2core_9_win64.dll)…");
        let bytes = Task {
            count: &|_, _| {},
            ..task.clone()
        };
        setup::download(OODLE_URL, &p, OODLE_SHA256, &bytes)?;
    }
    Ok(omni_formats::unreal::oodle::set_library(&p.to_string_lossy())?)
}

#[derive(Deserialize)]
struct Archive {
    repository: String,
    commit: String,
    files: indexmap::IndexMap<String, String>,
}

fn plain(s: &str) -> String {
    s.to_lowercase().chars().filter(|c| c.is_alphanumeric()).collect()
}

/// Sorts "1.10" after "1.9".
fn natural(s: &str) -> Vec<(bool, u64, String)> {
    let low = s.to_lowercase();
    let runs = low.as_bytes().chunk_by(|a, b| a.is_ascii_digit() == b.is_ascii_digit());
    runs.map(|r| {
        let t = String::from_utf8_lossy(r).into_owned();
        match t.parse() {
            Ok(n) => (false, n, String::new()),
            Err(_) => (true, 0, t),
        }
    })
    .collect()
}

/// The archive's file for a game known as any of `names`: the one at the root of its folder, else the most recent version
/// folder (test / beta / PTB builds last).
fn archive_pick<'a>(paths: impl Iterator<Item = &'a str>, names: &[&str]) -> Option<&'a str> {
    let wanted: Vec<String> = names.iter().map(|n| plain(n)).filter(|n| !n.is_empty()).collect();
    let mine = |p: &&str| {
        let folder = p.split('/').next().unwrap_or("");
        p.to_lowercase().ends_with(".usmap") && wanted.contains(&plain(folder))
    };
    let found: Vec<&str> = paths.filter(mine).collect();
    if let Some(p) = found.iter().find(|p| p.matches('/').count() == 1) {
        return Some(p);
    }
    let rank = |p: &str| {
        let folder = p.split('/').nth(1).unwrap_or("").to_lowercase();
        let test = ["ptb", "test", "beta", "demo", "playtest"]
            .iter()
            .any(|w| folder.contains(w));
        (!test, natural(&folder))
    };
    let mut best: Option<&str> = None;
    for p in found {
        if best.is_none_or(|b| rank(p) > rank(b)) {
            best = Some(p);
        }
    }
    best
}

fn quote(s: &str) -> String {
    let keep = |b: u8| b.is_ascii_alphanumeric() || b"_.-~/".contains(&b);
    s.bytes()
        .map(|b| {
            if keep(b) {
                (b as char).to_string()
            } else {
                format!("%{b:02X}")
            }
        })
        .collect()
}

fn archive_usmap(g: &Game, dest: &Path, task: &Task) -> Result<Option<PathBuf>> {
    let a: Archive = serde_json::from_str(ARCHIVE).context("unreal-mappings.json")?;
    let folder = files::file_name(Path::new(&g.root));
    let names = [g.title.as_str(), g.project.as_deref().unwrap_or(""), &folder];
    let Some(pick) = archive_pick(a.files.keys().map(String::as_str), &names) else {
        return Ok(None);
    };
    (task.say)(&format!("téléchargement des mappings communautaires ({pick})…"));
    let url = format!(
        "https://raw.githubusercontent.com/{}/{}/{}",
        a.repository,
        a.commit,
        quote(pick)
    );
    let bytes = Task {
        count: &|_, _| {},
        ..task.clone()
    };
    setup::download(&url, dest, &a.files[pick], &bytes)?;
    Ok(Some(dest.into()))
}

/// A `.usmap` put by the user in the game's workspace folder or in the game folder (first levels).
fn local_usmap(g: &Game) -> Option<PathBuf> {
    let mut levels = vec![vec![config::get().game_dir(&g.id)], vec![PathBuf::from(&g.root)]];
    for _ in 0..2 {
        let dirs = levels.last().into_iter().flatten().flat_map(|d| files::children(d));
        levels.push(dirs.filter(|p| p.is_dir()).collect());
    }
    let all = levels.into_iter().flatten().flat_map(|d| files::children(&d));
    all.into_iter()
        .find(|p| files::ext(p) == "usmap" && files::file_name(p) != "archive.usmap" && p.is_file())
}

/// Property layouts of the game (text), from the cache, else read from its executable; when that fails (protected or
/// unusual executable), from a `.usmap` found locally or in the community archive.
pub fn mappings(g: &Game, task: &Task) -> Result<String> {
    let exe = Path::new(g.exe.as_deref().unwrap_or(""));
    if !exe.is_file() {
        bail!("exécutable du jeu introuvable : les données Unreal ne peuvent pas être lues sans lui");
    }
    let mut sig = json!({"exe": exe.display().to_string(), "size": files::size(exe),
                         "mtime": files::mtime_ns(exe), "version": 1});
    let d = config::get().game_dir(&g.id);
    std::fs::create_dir_all(&d)?;
    let (meta, text_file) = (d.join("mappings.json"), d.join("mappings.txt"));
    let local = local_usmap(g);
    if let Some(u) = &local {
        sig["usmap"] = json!([u.display().to_string(), files::size(u), files::mtime_ns(u)]);
    }
    let same = files::read_json(&meta).is_some_and(|mut m| {
        // ("from" tells where the layouts came from, it is no part of the signature)
        m.as_object_mut().map(|m| m.shift_remove("from"));
        m == sig
    });
    if let (true, Ok(text)) = (same, std::fs::read_to_string(&text_file)) {
        return Ok(text);
    }
    let from_exe = || -> Result<Schema, String> {
        (task.say)("lecture des structures du jeu dans son exécutable…");
        let failed = |e: String| format!("lecture de l’exécutable impossible ({e})");
        let data = std::fs::read(exe).map_err(|e| failed(e.to_string()))?;
        let s = crate::logs::guarded("exécutable du jeu", || Ok(reflect::extract(&data)?));
        let s = s.map_err(|e| failed(e.to_string()))?;
        match s.structs.len() {
            n if n < MIN_STRUCTS => Err(format!("seulement {n} structures lues dans l’exécutable")),
            _ => Ok(s),
        }
    };
    let (schema, from) = match (&local, local.is_none().then(from_exe)) {
        (_, Some(Ok(s))) => (s, exe.to_path_buf()),
        (_, Some(Err(problem))) => {
            log::warn!("{}: {problem}, trying the community mappings", g.id);
            let found = archive_usmap(g, &d.join("archive.usmap"), task).map_err(|e| {
                match crate::progress::is_cancelled(&e) {
                    true => e,
                    false => anyhow!("{problem} ; archive de mappings injoignable ({e})"),
                }
            })?;
            let Some(u) = found else {
                bail!(
                    "{problem}, et ce jeu n’est pas dans l’archive de mappings communautaire : \
                     place un fichier .usmap (UE4SS / Dumper-7) dans {}",
                    d.display()
                );
            };
            sig["from"] = u.display().to_string().into();
            (reflect::from_usmap(&std::fs::read(&u)?)?, u)
        }
        (Some(u), _) => {
            sig["from"] = u.display().to_string().into();
            (reflect::from_usmap(&std::fs::read(u)?)?, u.clone())
        }
        (None, None) => unreachable!("one of the two is always tried"),
    };
    let (structs, enums) = (schema.structs.len(), schema.enums.len());
    log::info!(
        "{}: {structs} structures, {enums} enums read from {}",
        g.id,
        from.display()
    );
    let text = schema.to_text();
    files::write(&text_file, &text)?;
    files::write(&meta, sig.to_string())?;
    Ok(text)
}

/// The reader of a game, opened once per process.
pub fn open(g: &Game) -> Result<Arc<Reader>> {
    let mut open = OPEN.lock();
    let open = open.get_or_insert_default();
    if let Some(r) = open.get(&g.id) {
        return Ok(r.clone());
    }
    ensure_oodle(&quiet())?;
    let text = mappings(g, &quiet())?;
    let key = match g.extra.get("aes_key").and_then(Json::as_str).unwrap_or("") {
        "" => None,
        k => Some(aes::parse_key(k).ok_or_else(|| anyhow!("invalid AES key"))?),
    };
    let version = g.version.as_deref().filter(|v| !v.is_empty()).unwrap_or("5.1");
    let mut c = Containers::open(Path::new(g.paks.as_deref().unwrap_or("")), version, key)?;
    c.schema = Schema::from_text(&text)?;
    let r = Arc::new(Reader(c));
    open.insert(g.id.clone(), r.clone());
    Ok(r)
}

/// Closes one game, or all of them: each is opened again at its next use.
pub fn forget(id: Option<&str>) {
    let mut open = OPEN.lock();
    match (id, open.as_mut()) {
        (Some(id), Some(open)) => drop(open.remove(id)),
        _ => *open = None,
    }
}

// --------------------------------------------------------------------------------------------------------- reading
/// One export of a class: (package path, export name, class, size).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Row(pub String, pub String, pub String, pub u64);

#[derive(Clone, Debug)]
pub struct TextureInfo {
    /// Unreal pixel format.
    pub format: String,
    pub width: u32,
    pub height: u32,
    pub mips: u32,
    pub bytes: u64,
}

pub struct Reader(Containers);

fn stem(path: &str) -> &str {
    path.trim_end_matches(".uasset").trim_end_matches(".umap")
}

/// `a/b/c.Name` -> `a/b/c`
pub fn package_of(object: &str) -> &str {
    object.split('.').next().unwrap_or(object)
}

/// An export and what is needed to read it.
pub struct Export {
    pub pkg: Package,
    pub index: usize,
    pub class: String,
}

impl Reader {
    pub fn package_id(&self, path: &str) -> Option<u64> {
        self.0.package_id_of(path)
    }

    /// Game path of a package, without extension.
    pub fn package_path(&self, id: u64) -> Option<&str> {
        self.0.package_paths.get(&id).map(|p| stem(p))
    }

    fn ctx<'a>(&'a self, pkg: &'a Package) -> Ctx<'a> {
        Ctx {
            schema: &self.0.schema,
            names: &pkg.names,
            ue5: self.0.ue5_version,
        }
    }

    /// The first export of a class, else the main export of the package.
    fn open(&self, path: &str, class: Option<&str>) -> Result<Export> {
        let pkg = self.0.package(path)?;
        let of_class = class.and_then(|c| {
            let mut all = pkg.exports.iter();
            all.position(|e| e.flags & DEFAULT_OBJECT == 0 && self.0.class_name(&pkg, e.class) == c)
        });
        let index = of_class
            .or_else(|| main_export(&pkg))
            .ok_or_else(|| anyhow!("{path}: no export"))?;
        let class = self.0.class_name(&pkg, pkg.exports[index].class);
        Ok(Export { pkg, index, class })
    }

    /// Package index of `pkg` -> "package/path.Object" (imports of other packages give their package path).
    pub fn object(&self, pkg: &Package, i: i32) -> Option<String> {
        if i > 0 {
            let e = pkg.exports.get(i as usize - 1)?;
            return Some(format!("{}.{}", pkg.name, e.name));
        }
        let raw = *pkg.imports.get(usize::try_from(-(i as i64) - 1).ok()?)?;
        match obj_kind(raw) {
            ObjKind::Script(_) => self.0.resolve(pkg, raw).map(|(m, n)| format!("{m}.{n}")),
            ObjKind::Package(at, _) => {
                let imported = self.0.imported_packages(pkg, self.package_id(&pkg.name)?);
                self.package_path(*imported.get(at as usize)?).map(String::from)
            }
            _ => None,
        }
    }

    /// Exports of a class in every package, read in parallel.
    pub fn index(&self, class: &str) -> Vec<Row> {
        let mut paths: Vec<&String> = self.0.package_paths.values().collect();
        paths.sort();
        let read = |p: &&String| {
            let p = stem(p);
            let Ok(pkg) = self.0.package(p) else {
                return Vec::new();
            };
            let mut out = Vec::new();
            for e in pkg.exports.iter().filter(|e| e.flags & DEFAULT_OBJECT == 0) {
                if self.0.class_name(&pkg, e.class) == class {
                    out.push(Row(p.into(), e.name.clone(), class.into(), e.serial_size));
                }
            }
            out
        };
        paths.par_iter().map(read).flatten().collect()
    }

    /// Referenced packages and script objects.
    pub fn imports(&self, path: &str) -> Result<Vec<String>> {
        let pkg = self.0.package(path)?;
        Ok((1..=pkg.imports.len() as i32)
            .filter_map(|i| self.object(&pkg, -i))
            .collect())
    }

    pub fn properties(&self, path: &str, class: Option<&str>) -> Result<(Export, Props)> {
        let e = self.open(path, class)?;
        let default = e.pkg.exports[e.index].flags & DEFAULT_OBJECT != 0;
        let data = e.pkg.export_data(e.index);
        let (props, _) = omni_formats::unreal::props::read_object(&self.ctx(&e.pkg), &e.class, data, default)?;
        Ok((e, props))
    }

    /// Format and sizes, without the pixels.
    pub fn texture_info(&self, path: &str) -> Option<TextureInfo> {
        let e = self.open(path, None).ok()?;
        let ctx = self.ctx(&e.pkg);
        let t = assets::read_texture_opt(&self.0, &ctx, &e.pkg, e.index, &e.class, false).ok()?;
        let fmt = assets::omni_format(&t.format);
        Some(TextureInfo {
            bytes: t.mips.iter().map(|m| mip_nbytes(fmt, m.width, m.height) as u64).sum(),
            mips: t.mips.len() as u32,
            width: t.width,
            height: t.height,
            format: t.format,
        })
    }

    /// (format, mips largest first); `max_dim` > 0 drops the mips larger than that size when smaller ones exist.
    #[allow(clippy::type_complexity)]
    pub fn texture(&self, path: &str, max_dim: u32) -> Result<(&'static str, Vec<(u32, u32, Vec<u8>)>)> {
        let e = self.open(path, None)?;
        let t = assets::read_texture(&self.0, &self.ctx(&e.pkg), &e.pkg, e.index, &e.class)?;
        let fits = |m: &assets::Mip| m.width.max(m.height) <= max_dim;
        let limit = max_dim > 0 && t.mips.iter().any(|m| m.data.is_some() && fits(m));
        let mut out = Vec::new();
        for m in t.mips.iter().filter(|m| !limit || fits(m)) {
            if let Some(d) = &m.data {
                out.push((m.width, m.height, assets::convert_mip(&t.format, m.width, m.height, d)?));
            }
        }
        Ok((assets::omni_format(&t.format), out))
    }

    pub fn sound(&self, path: &str) -> Result<Vec<u8>> {
        let e = self.open(path, Some("SoundWave"))?;
        Ok(assets::read_sound(&self.0, &self.ctx(&e.pkg), &e.pkg, e.index, &e.class)?.data)
    }

    /// Geometry in Unreal units (centimetres, Z up, left-handed) and the material of each slot.
    pub fn mesh(&self, path: &str, skeletal: bool, max_lods: usize) -> Result<(mesh::Mesh, Vec<Option<String>>)> {
        if skeletal {
            let e = self.open(path, Some("SkeletalMesh"))?;
            let m = skel::read_skeletal_mesh(&self.0, &self.ctx(&e.pkg), &e.pkg, e.index, &e.class, max_lods)?;
            let slots = m.materials.iter().map(|i| self.object(&e.pkg, *i)).collect();
            return Ok((m, slots));
        }
        let e = self.open(path, Some("StaticMesh"))?;
        let m = mesh::read_static_mesh(&self.0, &self.ctx(&e.pkg), &e.pkg, e.index, &e.class, max_lods)?;
        let slots = self.static_slots(&e, &m.props);
        Ok((m, slots))
    }

    fn static_slots(&self, e: &Export, props: &Props) -> Vec<Option<String>> {
        let slot = |m: &Value| self.object(&e.pkg, m.field("MaterialInterface")?.as_object()?);
        prop(props, "StaticMaterials")
            .map(|v| v.as_array().iter().map(slot).collect())
            .unwrap_or_default()
    }

    /// Material of each slot of a mesh, without its geometry.
    pub fn mesh_materials(&self, path: &str, skeletal: bool) -> Result<Vec<Option<String>>> {
        if skeletal {
            return Ok(self.mesh(path, true, 0)?.1);
        }
        let (e, props) = self.properties(path, Some("StaticMesh"))?;
        Ok(self.static_slots(&e, &props))
    }
}

/// A property by name (the last one when an array is stored as repeated properties).
pub fn prop<'a>(props: &'a [(String, Value)], name: &str) -> Option<&'a Value> {
    props.iter().rev().find(|p| p.0 == name).map(|p| &p.1)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_archive_prefers_released_versions() {
        let paths = [
            "Some Game/1.9/M.usmap",
            "Some Game/1.10/M.usmap",
            "Some Game/2.0 PTB/M.usmap",
            "Other/M.usmap",
            "Other/1.0/M.usmap",
        ];
        let pick = |n: &[&str]| archive_pick(paths.into_iter(), n);
        assert_eq!(pick(&["", "some-game"]), Some("Some Game/1.10/M.usmap"));
        assert_eq!(pick(&["OTHER"]), Some("Other/M.usmap"));
        assert_eq!(pick(&["", "?"]), None);
    }

    #[test]
    fn the_archive_list_is_complete() {
        let a: Archive = serde_json::from_str(ARCHIVE).unwrap();
        assert!(a.files.len() > 100 && a.commit.len() == 40);
        assert!(a.files.values().all(|s| s.len() == 64));
        assert_eq!(quote("A B/é.usmap"), "A%20B/%C3%A9.usmap");
    }
}
