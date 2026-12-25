//! Updates: the latest GitHub release of omni, downloaded, checked against its SHA-256 sums and run.
//!
//! The repository is public, so everything is read anonymously. Nothing is installed without the user asking: `check`
//! only reports, `download` + `install` run when they press the button.
//!
//! The sums come from the same place as the installer, so they only prove the download is intact: the release key
//! (ed25519, `RELEASE_KEY`) signs `SHA256SUMS.txt` (`SHA256SUMS.txt.sig`, `cargo xtask sign`) and an installer is
//! run only when that signature and its sum are both right. Anything missing refuses the update. The signed sums name
//! the installer with its version, so an old signed installer cannot be served as a newer release.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::{Duration, Instant};

use anyhow::{bail, Result};
use omni_formats::sign;
use parking_lot::Mutex;
use serde_json::{json, Value};

use crate::progress::Task;
use crate::{config, http, VERSION};

const LATEST: &str = "https://api.github.com/repos/WissemBad/omni/releases/latest";
const CACHE: Duration = Duration::from_secs(6 * 3600);
const SUMS: &str = "SHA256SUMS.txt";
const SIGNATURE: &str = "SHA256SUMS.txt.sig";
/// Public key of the release signatures (hex, 32 bytes).
const RELEASE_KEY: &str = "8cfd8af96cf3eaac45c2073dcba48e84f2e260570b3b2f2567a05ec7d1759c04";

fn version(v: &str) -> Vec<u64> {
    let mut out: Vec<u64> = v
        .split(|c: char| !c.is_ascii_digit())
        .filter(|p| !p.is_empty())
        .take(3)
        .map(|p| p.parse().unwrap_or(u64::MAX))
        .collect();
    if out.is_empty() {
        out.push(0);
    }
    out
}

/// `{current, latest, available, notes, url, asset, error}`; cached for six hours.
pub fn check(force: bool) -> Value {
    static LAST: Mutex<Option<(Instant, Value)>> = Mutex::new(None);
    let mut last = LAST.lock();
    if let (false, Some((at, v))) = (force, last.as_ref()) {
        if at.elapsed() < CACHE {
            return v.clone();
        }
    }
    let v = look(VERSION);
    *last = Some((Instant::now(), v.clone()));
    v
}

fn look(current: &str) -> Value {
    let mut out = json!({"current": current, "latest": current, "available": false, "notes": "", "url": "",
                         "asset": null, "error": ""});
    let rel: Result<Value> = http::bytes(LATEST, http::GITHUB_JSON, 15).and_then(|b| Ok(serde_json::from_slice(&b)?));
    let rel = match rel {
        Ok(r) => r,
        Err(e) => {
            out["error"] = match e.downcast_ref::<http::Status>() {
                Some(http::Status(404)) => "Aucune version publiée.".into(),
                Some(http::Status(c)) => format!("GitHub : {c}").into(),
                None => format!("Vérification impossible : {e}").into(),
            };
            return out;
        }
    };
    let Some(tag) = rel["tag_name"].as_str() else {
        out["error"] = "Vérification impossible : réponse inattendue de GitHub".into();
        return out;
    };
    let latest = tag.trim_start_matches('v');
    out["latest"] = latest.into();
    out["notes"] = rel["body"].as_str().unwrap_or("").into();
    out["url"] = rel["html_url"].as_str().unwrap_or("").into();
    let assets = rel["assets"].as_array().cloned().unwrap_or_default();
    let url = |name: &str| {
        assets
            .iter()
            .find(|a| a["name"] == name)
            .map_or(Value::Null, |a| a["browser_download_url"].clone())
    };
    if let Some(a) = assets.iter().find(|a| a["name"].as_str().is_some_and(is_installer)) {
        out["asset"] = json!({"url": a["browser_download_url"], "name": a["name"], "size": a["size"],
                              "sums": url(SUMS), "sig": url(SIGNATURE)});
        out["available"] = (version(latest) > version(current)).into();
    }
    out
}

fn is_installer(name: &str) -> bool {
    name.strip_prefix("Omni-Setup-")
        .and_then(|n| n.strip_suffix(".exe"))
        .is_some_and(|v| !v.is_empty() && v.bytes().all(|c| c.is_ascii_digit() || c == b'.'))
}

/// `<sha256>  <file>` lines (sha256sum format) -> {file: sha256}.
fn parse_sums(text: &str) -> HashMap<String, String> {
    text.lines()
        .filter_map(|l| {
            let (h, rest) = l.split_at_checked(64)?;
            let name = rest.trim_start();
            let ok = h.bytes().all(|c| c.is_ascii_hexdigit()) && name.len() < rest.len();
            let name = name.strip_prefix('*').unwrap_or(name).trim_end();
            (ok && !name.is_empty()).then(|| (name.to_string(), h.to_lowercase()))
        })
        .collect()
}

/// `{file: sha256}` of a sums file whose release signature is right, else an error.
fn verified_sums(sums: &[u8], signature: &[u8], key: &str) -> Result<HashMap<String, String>> {
    if key.is_empty() {
        bail!("cette version d'omni ne connaît pas la clé des mises à jour : téléchargez-la depuis GitHub");
    }
    let sig = std::str::from_utf8(signature).ok().and_then(|s| http::unhex(s.trim()));
    let (Some(public), Some(sig)) = (http::unhex(key), sig) else {
        bail!("signature de la mise à jour illisible : téléchargement refusé");
    };
    if !sign::verify(&public, sums, &sig) {
        bail!("signature de la mise à jour invalide : téléchargement refusé");
    }
    Ok(parse_sums(&String::from_utf8_lossy(sums)))
}

/// The installer into `<workspace>/updates`, checked against the release's signed SHA256SUMS.txt.
pub fn download(info: &Value, task: &Task) -> Result<PathBuf> {
    fetch(info, task, &config::get().workspace.join("updates"), RELEASE_KEY)
}

fn fetch(info: &Value, task: &Task, folder: &Path, key: &str) -> Result<PathBuf> {
    let text = |k: &str| info["asset"][k].as_str().unwrap_or("");
    let (name, latest) = (text("name"), info["latest"].as_str().unwrap_or(""));
    if name.is_empty() {
        bail!("aucun installeur dans cette version");
    }
    // the name is what the signature covers: it must be the announced version, and a newer one than this
    if name != format!("Omni-Setup-{latest}.exe") {
        bail!("l'installeur ne correspond pas à la version annoncée : téléchargement refusé");
    }
    if version(latest) <= version(VERSION) {
        bail!("cette version n'est pas plus récente : téléchargement refusé");
    }
    if text("sums").is_empty() || text("sig").is_empty() {
        bail!("cette version n'est pas signée : téléchargement refusé");
    }
    let small = |k: &str| http::bytes(text(k), "application/octet-stream", 60);
    let sums = verified_sums(&small("sums")?, &small("sig")?, key)?;
    let Some(expected) = sums.get(name) else {
        bail!("l'installeur n'est pas listé dans les sommes signées : téléchargement refusé");
    };
    let dest = folder.join(name);
    http::download(
        text("url"),
        "application/octet-stream",
        &dest,
        expected,
        task.count,
        &task.cancel,
        |_| "somme de contrôle de l'installeur inattendue : téléchargement refusé".into(),
    )?;
    Ok(dest)
}

/// Run the installer silently; it closes omni and starts the new version (Inno Setup restart manager).
pub fn install(path: &Path) -> Result<()> {
    let mut c = Command::new(path);
    c.args(["/SILENT", "/CLOSEAPPLICATIONS", "/RESTARTAPPLICATIONS"]);
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        // DETACHED_PROCESS, and out of the job object that ends the children of omni with it
        c.creation_flags(0x0000_0008 | 0x0100_0000);
    }
    c.spawn()?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::http::fake;
    use crate::progress::quiet;

    const SEED: [u8; 32] = [7; 32];

    #[test]
    fn versions_compare_numerically() {
        assert!(version("v0.10.0") > version("0.9.9"));
        assert_eq!(version("1.0"), [1, 0]);
        assert_eq!(version(""), [0]);
    }

    #[test]
    fn sums_files_are_parsed() {
        let (a, b) = ("a".repeat(64), "B".repeat(64));
        let m = parse_sums(&format!("{a}  Omni-Setup-1.0.0.exe\n{b} *x y.zip\nnoise\n"));
        assert_eq!(m.len(), 2);
        assert_eq!(m["Omni-Setup-1.0.0.exe"], a);
        assert_eq!(m["x y.zip"], "b".repeat(64));
    }

    fn release(tag: &str, assets: Value) -> Value {
        fake::serve(
            LATEST,
            json!({"tag_name": tag, "body": "notes", "assets": assets}).to_string(),
        );
        look("0.3.1")
    }

    #[test]
    fn a_newer_release_is_reported() {
        let v = release(
            "v0.4.0",
            json!([{"browser_download_url": "u1", "name": "Omni-Setup-0.4.0.exe", "size": 5},
                   {"browser_download_url": "u2", "name": SUMS, "size": 1}]),
        );
        assert_eq!((&v["available"], &v["latest"]), (&json!(true), &json!("0.4.0")));
        assert_eq!((&v["asset"]["sums"], &v["asset"]["sig"]), (&json!("u2"), &Value::Null));
        // nothing to install, or the same version
        assert_eq!(release("v0.4.0", json!([]))["available"], false);
        assert_eq!(
            release("v0.3.1", json!([{"name": "Omni-Setup-0.3.1.exe"}]))["available"],
            false
        );
    }

    #[test]
    fn no_release_yet() {
        assert!(look("1.0.0")["error"].as_str().unwrap().contains("Aucune"));
    }

    struct Case {
        sums: bool,
        sig: bool,
        tamper_sig: bool,
        tamper_exe: bool,
        listed: bool,
        latest: &'static str,
        version: &'static str,
        key: bool,
    }
    const GOOD: Case = Case {
        sums: true,
        sig: true,
        tamper_sig: false,
        tamper_exe: false,
        listed: true,
        latest: "99.9.9",
        version: "99.9.9",
        key: true,
    };

    /// Downloads a release made by hand: the installer, or the reason of the refusal.
    fn attempt(c: Case) -> Result<Vec<u8>, String> {
        let d = tempfile::tempdir().unwrap();
        let exe = b"MZ installer".to_vec();
        let name = format!("Omni-Setup-{}.exe", c.version);
        let listed = if c.listed { name.as_str() } else { "other.exe" };
        let body = format!("{}  {listed}\n", http::sha256(&exe));
        let mut sig = sign::sign(&SEED, body.as_bytes()).unwrap();
        sig[0] ^= c.tamper_sig as u8;
        fake::serve("u-exe", if c.tamper_exe { b"MZ other".to_vec() } else { exe });
        fake::serve("u-sums", body);
        fake::serve("u-sig", http::hex(&sig));
        let url = |on: bool, u: &str| if on { json!(u) } else { Value::Null };
        let info = json!({"latest": c.latest, "asset": {"url": "u-exe", "name": name, "size": 12,
                          "sums": url(c.sums, "u-sums"), "sig": url(c.sig, "u-sig")}});
        let key = if c.key {
            http::hex(&sign::public_key(&SEED).unwrap())
        } else {
            String::new()
        };
        let r = fetch(&info, &quiet(), d.path(), &key);
        let left = crate::files::children(d.path()).len();
        match r {
            Ok(p) => {
                assert_eq!(left, 1);
                Ok(std::fs::read(p).unwrap())
            }
            Err(e) => {
                assert_eq!(left, 0, "nothing is left of a refused update");
                Err(e.to_string())
            }
        }
    }

    #[test]
    fn a_signed_release_downloads() {
        assert_eq!(attempt(GOOD).unwrap(), b"MZ installer");
    }

    #[test]
    fn an_unsigned_or_altered_release_is_refused() {
        for (c, why) in [
            (Case { sums: false, ..GOOD }, "pas signée"),
            (Case { sig: false, ..GOOD }, "pas signée"),
            (
                Case {
                    tamper_sig: true,
                    ..GOOD
                },
                "invalide",
            ),
            (Case { listed: false, ..GOOD }, "pas listé"),
            (
                Case {
                    tamper_exe: true,
                    ..GOOD
                },
                "somme de contrôle",
            ),
            // an old installer, rightly signed in its time, announced as a newer version or as itself
            (
                Case {
                    version: "0.1.0",
                    ..GOOD
                },
                "ne correspond pas",
            ),
            (
                Case {
                    version: "0.1.0",
                    latest: "0.1.0",
                    ..GOOD
                },
                "pas plus récente",
            ),
            (Case { key: false, ..GOOD }, "clé"),
        ] {
            let e = attempt(c).unwrap_err();
            assert!(e.contains(why), "{e} / {why}");
        }
    }
}
