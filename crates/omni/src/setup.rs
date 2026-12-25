//! First-run setup: find the game, fetch the names and the model compiler.
//!
//! omni ships without any game data. Setting up means:
//!   1. game      folder of the game holding `Runtime/*.rpkg` (detected in the Steam libraries, or chosen); its packages
//!      are read in place, or extracted into `Assets/Sorted` when asked (native extractor, only the resource types omni
//!      uses, resumable);
//!   2. names     the readable paths of the resources (glacier-modding/Bond-Hashes, MIT), turned into a lookup database
//!      (a pinned release checked against its SHA-256; "update" takes the latest one, checked against the SHA-256 GitHub
//!      publishes for it);
//!   3. gmod      Garry's Mod (detected in Steam): player animations and the folder the addon is linked into;
//!   4. studiomdl the model compiler (StudioMDL-CE, downloaded and checked against pinned SHA-256 sums).
//!
//! Each step reports `ok` and what is missing; the interface runs the long ones as jobs.

use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{anyhow, bail, Result};
use omni_formats::rpkg;
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::progress::{Cancelled, Task};
use crate::{config, files, http, windows};

/// Resource types the sources read (kept in sync with the `archive.index` calls of `sources::glacier`).
pub const NEEDED_TYPES: [&str; 22] = [
    "ALOC", "ASET", "BORG", "DLGE", "ECPB", "ECPT", "MATE", "MATI", "MATT", "PRIM", "TBLU", "TEMP", "TEXD", "TEXT",
    "WBNK", "WSGB", "WSGT", "WSWB", "WSWT", "WWEM", "WWES", "WWEV",
];

pub const NAMES_REPO: &str = "glacier-modding/Bond-Hashes";
/// Tag and SHA-256 of the archive.
pub const NAMES_RELEASE: (&str, &str) = (
    "v19",
    "3585a1ac358bc54912b072ab71b2df895ad2efb7e846e7586e97d9983f91b025",
);
pub const NAMES_ASSET: &str = "latest-hashes.7z";
const STUDIOMDL_BASE: &str =
    "https://raw.githubusercontent.com/DeadZoneLuna/StudioMDL-CE/87b85ab8181e4a0f5928791383280f4fcc12ae3f/bin/x64/";
pub const STUDIOMDL_FILES: [(&str, &str); 6] = [
    (
        "cestudiomdl.exe",
        "bc5cbbcb1444d539d35a36afdc7a84b7419839fd1b15674e2d0ec6ffc37e0758",
    ),
    (
        "cefilesystem_stdio.dll",
        "db73c645ef0f0d17c303e5cb751981432252edca7af2ee543c07a6b34bb6bd4f",
    ),
    (
        "cetr0.dll",
        "ee91fca6f31005f25aee80fd74a3b9586a603634a8d7adf5d505dcdf40a5b10b",
    ),
    (
        "cevphysics.dll",
        "d5ed5ccc0622e0a544dc22ea3c81246142f5ca88c9f5dc7034f0fa36456fc7a4",
    ),
    (
        "cevstdlib.dll",
        "a001652e249475af802b0777be6f3aec2a541060ac3d37ee8402cf1097671c74",
    ),
    // FBX SDK the compiler is linked against: without it cestudiomdl.exe exits at once, without any output
    (
        "celfbxsdk.dll",
        "f270b20231b27212ba5321adf5f4eade8aecb74c77dea5ab95fd42cff7af8d1c",
    ),
];
const GAME_NAMES: [&str; 2] = ["007 first light", "first light"];

// ------------------------------------------------------------------------------------------------ game
fn chunks(dir: &Path) -> Vec<PathBuf> {
    files::children(dir)
        .into_iter()
        .filter(|p| {
            let n = files::file_name(p).to_lowercase();
            n.starts_with("chunk") && n.ends_with(".rpkg")
        })
        .collect()
}

/// (folder with the packages, [.rpkg]) for a game folder: `Runtime` inside, the folder itself, or one level up.
pub fn game_packages(folder: &Path) -> Option<(PathBuf, Vec<PathBuf>)> {
    if !folder.is_dir() {
        return None;
    }
    let runtime = |dirs: &[PathBuf]| -> Vec<PathBuf> {
        dirs.iter()
            .map(|d| d.join("Runtime"))
            .filter(|d| d.is_dir())
            .take(3)
            .collect()
    };
    let first = files::children(folder);
    let mut cands = vec![folder.join("Runtime"), folder.to_path_buf()];
    cands.extend(runtime(&first));
    let found = |c: PathBuf| Some(chunks(&c)).filter(|p| !p.is_empty()).map(|p| (c, p));
    if let Some(r) = cands.into_iter().find_map(found) {
        return Some(r);
    }
    let second: Vec<PathBuf> = first.iter().flat_map(|d| files::children(d)).collect();
    runtime(&second).into_iter().find_map(found)
}

/// The game in the Steam libraries (looked up at most every 30 s: `status()` is called on every page load).
pub fn detect_game() -> Option<PathBuf> {
    static LAST: Mutex<Option<(Instant, Option<PathBuf>)>> = Mutex::new(None);
    let mut l = LAST.lock();
    if let Some((at, p)) = l.as_ref() {
        if at.elapsed() < Duration::from_secs(30) {
            return p.clone();
        }
    }
    let p = windows::find_steam_game(&GAME_NAMES).filter(|p| game_packages(p).is_some());
    *l = Some((Instant::now(), p.clone()));
    p
}

/// The folder of the game: the setting, else the one Steam installed.
pub fn game_folder() -> Option<PathBuf> {
    config::get().game.clone().or_else(detect_game)
}

pub fn assets_ok(root: &Path) -> Value {
    let chunks: Vec<PathBuf> = files::children(root)
        .into_iter()
        .filter(|c| files::file_name(c).starts_with("chunk") && c.is_dir())
        .collect();
    let ok = ["PRIM", "TEXT", "MATI", "TEMP"]
        .iter()
        .all(|t| chunks.iter().any(|c| c.join(t).is_dir()));
    let names: Vec<String> = chunks.iter().map(|c| files::file_name(c)).collect();
    json!({"path": root.display().to_string(), "ok": ok, "chunks": names})
}

pub fn names_ok() -> Value {
    let f = config::get().hash_list();
    let n = files::size(&f);
    json!({"path": f.display().to_string(), "ok": n > 1_000_000, "bytes": n})
}

/// The compiler and, when it is the copy omni downloads, every file it needs next to it.
pub fn studiomdl_ok() -> Value {
    let c = config::get();
    let mut ok = c.studiomdl.is_file();
    let own = c.tools().join("studiomdl-ce");
    if ok && c.studiomdl.parent() == Some(own.as_path()) {
        ok = STUDIOMDL_FILES.iter().all(|(n, _)| own.join(n).is_file());
    }
    json!({"path": c.studiomdl.display().to_string(), "ok": ok})
}

pub fn gmod_ok() -> Value {
    let g = &config::get().gmod;
    json!({"path": g.display().to_string(), "ok": g.join("garrysmod").join("garrysmod_dir.vpk").is_file(),
           "gmad": g.join("bin").join("gmad.exe").is_file()})
}

/// The `ok` of one of the reports above.
pub fn ok(v: &Value) -> bool {
    v["ok"].as_bool().unwrap_or(false)
}

/// What is configured and what is missing, step by step (`ready`: browsing works, `can_convert`: models too).
pub fn status() -> Value {
    let c = config::get();
    let game = game_folder();
    let pk = game.as_deref().and_then(game_packages);
    let (mut a, n, g, s) = (assets_ok(&c.assets_sorted()), names_ok(), gmod_ok(), studiomdl_ok());
    if let (false, Some((dir, _))) = (ok(&a), &pk) {
        // nothing extracted, but the installed game's packages are read in place: no extraction needed
        a = json!({"path": dir.display().to_string(), "ok": true, "chunks": [], "direct": true});
    }
    let ready = ok(&a) && ok(&n);
    let convert = ready && ok(&g) && ok(&s);
    let packages: Vec<String> = pk
        .iter()
        .flat_map(|(_, p)| p.iter().map(|p| files::file_name(p)))
        .collect();
    json!({
        "game": {"path": game.as_ref().map(|g| g.display().to_string()).unwrap_or_default(), "ok": pk.is_some(),
                 "packages": packages, "detected": game.is_some() && c.game.is_none()},
        "assets": a, "names": n, "gmod": g, "studiomdl": s,
        "ready": ready,
        "can_convert": convert,
        "data_dir": c.home().display().to_string(), "free_bytes": windows::free_bytes(&c.home()),
    })
}

// ------------------------------------------------------------------------------------------------ downloads
/// Download to `dest` (atomic), checked against its SHA-256.
pub fn download(url: &str, dest: &Path, sha256: &str, task: &Task) -> Result<()> {
    http::download(url, "", dest, sha256, task.count, &task.cancel, |got| {
        format!(
            "{}: somme de contrôle inattendue ({}…) : fichier refusé",
            files::file_name(dest),
            &got[..12]
        )
    })
}

pub fn release_url(repo: &str, tag: &str) -> String {
    format!("https://github.com/{repo}/releases/download/{tag}/{NAMES_ASSET}")
}

/// (tag, SHA-256) of the names in the latest release of `repo`, from the digest GitHub publishes for it.
fn latest_release(repo: &str) -> Result<(String, String)> {
    let url = format!("https://api.github.com/repos/{repo}/releases/latest");
    let rel: Value = serde_json::from_slice(&http::bytes(&url, http::GITHUB_JSON, 30)?)?;
    let tag = rel["tag_name"].as_str().unwrap_or("?");
    let digest = rel["assets"]
        .as_array()
        .into_iter()
        .flatten()
        .find(|a| a["name"] == NAMES_ASSET)
        .and_then(|a| a["digest"].as_str())
        .unwrap_or("");
    match digest.strip_prefix("sha256:") {
        Some(sha) if sha.len() == 64 => Ok((tag.into(), sha.to_lowercase())),
        _ => bail!("{repo} {tag} : pas de somme SHA-256 publiée pour {NAMES_ASSET}, mise à jour refusée"),
    }
}

/// `hash_list.txt` of a glacier-modding names release into `folder`: the pinned (tag, SHA-256), or with `latest` the
/// newest release, checked against its published SHA-256. Returns the release tag.
pub fn fetch_hash_list(repo: &str, pinned: (&str, &str), folder: &Path, latest: bool, task: &Task) -> Result<String> {
    let (tag, sha) = if latest {
        latest_release(repo)?
    } else {
        (pinned.0.to_string(), pinned.1.to_string())
    };
    std::fs::create_dir_all(folder)?;
    let archive = folder.join(NAMES_ASSET);
    (task.say)(&format!(
        "téléchargement de la liste des noms ({} {tag})…",
        repo.rsplit('/').next().unwrap_or(repo)
    ));
    download(&release_url(repo, &tag), &archive, &sha, task)?;
    (task.say)("décompression…");
    let r = unpack(&archive, "hash_list.txt", folder);
    let _ = std::fs::remove_file(&archive);
    r.map(|_| tag)
}

/// One named file of a .7z into `folder` (whatever else the archive holds is ignored).
fn unpack(archive: &Path, name: &str, folder: &Path) -> Result<()> {
    let mut r = sevenz_rust2::ArchiveReader::open(archive, sevenz_rust2::Password::empty())?;
    let dest = folder.join(name);
    let tmp = files::scratch(&dest);
    let mut found = Ok(false);
    r.for_each_entries(|e, data| {
        if e.name() != name {
            return Ok(true);
        }
        found = std::fs::File::create(&tmp)
            .and_then(|mut f| std::io::copy(data, &mut f))
            .map(|_| true);
        Ok(false)
    })?;
    let done = found.map_err(anyhow::Error::from).and_then(|f| match f {
        true => Ok(std::fs::rename(&tmp, &dest)?),
        false => Err(anyhow!("{name} absent de l’archive")),
    });
    if done.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    done
}

/// Download the 007 names (Bond-Hashes) and rebuild the lookup database. `release` is called before the old database
/// is deleted (the running source keeps it open, which Windows does not allow to delete).
pub fn fetch_names(latest: bool, task: &Task, release: impl FnOnce()) -> Result<Value> {
    let c = config::get();
    fetch_hash_list(NAMES_REPO, NAMES_RELEASE, &c.names_dir(), latest, task)?;
    release();
    files::remove_file(&c.names_db())?;
    Ok(names_ok())
}

/// StudioMDL-CE into `<data>/tools/studiomdl-ce` (files pinned by commit and SHA-256).
pub fn fetch_studiomdl(task: &Task) -> Result<Value> {
    let dest = config::get().tools().join("studiomdl-ce");
    for (i, (name, sha)) in STUDIOMDL_FILES.iter().enumerate() {
        (task.say)(&format!("téléchargement de {name}…"));
        let one = Task {
            count: &|_, _| {},
            ..task.clone()
        };
        download(&format!("{STUDIOMDL_BASE}{name}"), &dest.join(name), sha, &one)?;
        (task.count)(i as u64 + 1, STUDIOMDL_FILES.len() as u64);
    }
    config::update(|c| c.studiomdl = config::find_studiomdl(&c.tools(), &crate::settings::text("paths", "studiomdl")));
    Ok(studiomdl_ok())
}

// ------------------------------------------------------------------------------------------------ extraction
/// Disk space the extraction needs: the size of the wanted resources, from the package tables.
pub fn estimate(packages: &[PathBuf]) -> Result<Value> {
    let (mut bytes, mut count) = (0u64, 0u64);
    for p in packages {
        for e in rpkg::open(p).map_err(|e| anyhow!(e))?.entries {
            if NEEDED_TYPES.contains(&e.type_name().as_str()) {
                bytes += e.data_size as u64;
                count += 1;
            }
        }
    }
    Ok(json!({"bytes": bytes, "files": count}))
}

/// Extract the needed resources of the game's packages into `Assets/Sorted` (resumable).
pub fn extract_assets(game: &Path, task: &Task) -> Result<Value> {
    let Some((_, pkgs)) = game_packages(game) else {
        bail!(
            "aucun package .rpkg dans {} (le dossier du jeu contient normalement Runtime/chunk0.rpkg)",
            game.display()
        );
    };
    let root = config::get().assets_sorted();
    std::fs::create_dir_all(&root)?;
    let names: Vec<String> = pkgs.iter().map(|p| files::file_name(p)).collect();
    (task.say)(&format!("{} package(s) : {}", pkgs.len(), names.join(", ")));
    let types: HashSet<String> = NEEDED_TYPES.iter().map(|t| t.to_string()).collect();
    let r = std::thread::scope(|s| {
        let th = s.spawn(|| rpkg::extract(&pkgs, &root, &types));
        while !th.is_finished() {
            if task.cancel.is_set() {
                rpkg::cancel();
            }
            let (done, total) = rpkg::progress();
            (task.count)(done, total);
            std::thread::sleep(Duration::from_millis(200));
        }
        th.join()
    });
    let st = match r {
        Ok(Ok(st)) => st,
        Ok(Err(e)) if e == "cancelled" => return Err(Cancelled.into()),
        Ok(Err(e)) => bail!(e),
        Err(_) => bail!("l’extraction s’est arrêtée sur une erreur interne"),
    };
    let (done, total) = rpkg::progress();
    (task.count)(done, total);
    (task.say)(&format!(
        "{} fichiers écrits, {} déjà présents, {} erreurs",
        st.written,
        st.skipped,
        st.errors.len()
    ));
    Ok(
        json!({"written": st.written, "skipped": st.skipped, "removed": st.removed, "bytes": st.bytes,
              "errors": st.errors, "by_type": st.by_type}),
    )
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::{fake, sha256};
    use crate::progress::quiet;

    /// `hash_list.txt` holding "00ABCDEF,[assembly:/x.prim]\n", as py7zr packs it.
    const PACKED: &[u8] = include_bytes!("../tests/data/hash_list.7z");

    #[test]
    fn a_download_is_checked() {
        let d = tempfile::tempdir().unwrap();
        fake::serve("https://x/f", "payload");
        let dest = d.path().join("f");
        download("https://x/f", &dest, &sha256(b"payload"), &quiet()).unwrap();
        assert_eq!(std::fs::read(&dest).unwrap(), b"payload");
        std::fs::remove_file(&dest).unwrap();
        let e = download("https://x/f", &dest, &sha256(b"other"), &quiet()).unwrap_err();
        assert!(e.to_string().contains("refusé"));
        assert!(files::children(d.path()).is_empty(), "nothing is left behind");
    }

    #[test]
    fn a_cancelled_download_leaves_nothing() {
        let d = tempfile::tempdir().unwrap();
        fake::serve("https://x/f", "payload");
        let t = quiet();
        t.cancel.set();
        let e = download("https://x/f", &d.path().join("f"), "", &t).unwrap_err();
        assert!(crate::progress::is_cancelled(&e));
        assert!(files::children(d.path()).is_empty());
    }

    #[test]
    fn the_pinned_names_need_no_api_call() {
        let d = tempfile::tempdir().unwrap();
        fake::serve(&release_url("o/r", "v1"), PACKED);
        let sha = sha256(PACKED);
        let tag = fetch_hash_list("o/r", ("v1", &sha), d.path(), false, &quiet()).unwrap();
        assert_eq!(tag, "v1");
        let text = std::fs::read(d.path().join("hash_list.txt")).unwrap();
        assert!(text.starts_with(b"00ABCDEF"));
        assert_eq!(files::children(d.path()).len(), 1, "the archive is gone");
        assert!(!fake::seen().iter().any(|u| u.contains("api.github.com")));
        let zero = "0".repeat(64);
        assert!(fetch_hash_list("o/r", ("v1", &zero), &d.path().join("n"), false, &quiet()).is_err());
        assert!(files::children(&d.path().join("n")).is_empty());
    }

    fn latest(digest: Value) -> Result<String> {
        let d = tempfile::tempdir().unwrap();
        fake::serve(&release_url("o/r", "v2"), PACKED);
        fake::serve(
            "https://api.github.com/repos/o/r/releases/latest",
            json!({"tag_name": "v2", "assets": [{"name": NAMES_ASSET, "digest": digest}]}).to_string(),
        );
        fetch_hash_list("o/r", ("v1", "x"), d.path(), true, &quiet())
    }

    #[test]
    fn the_latest_names_are_checked_against_the_published_sum() {
        assert_eq!(latest(json!("sha256:".to_string() + &sha256(PACKED))).unwrap(), "v2");
        let bad = latest(json!("sha256:".to_string() + &"1".repeat(64))).unwrap_err();
        assert!(bad.to_string().contains("refusé"));
    }

    #[test]
    fn the_latest_names_without_a_published_sum_are_refused() {
        for d in [Value::Null, json!(""), json!("md5:abc"), json!("sha256:short")] {
            assert!(latest(d).unwrap_err().to_string().contains("refusée"));
        }
        assert!(!fake::seen().iter().any(|u| u.contains("releases/download")));
    }

    #[test]
    fn packages_are_found_around_the_folder() {
        let d = tempfile::tempdir().unwrap();
        let rt = d.path().join("Common/Game/Runtime");
        std::fs::create_dir_all(&rt).unwrap();
        std::fs::write(rt.join("chunk0.rpkg"), "").unwrap();
        for p in ["", "Common", "Common/Game", "Common/Game/Runtime"] {
            assert_eq!(game_packages(&d.path().join(p)).unwrap().0, rt, "{p}");
        }
        assert!(game_packages(&d.path().join("nope")).is_none());
    }
}
