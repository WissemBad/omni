//! The version of omni: `Cargo.toml` decides, the interface and the changelog follow.

use std::path::Path;

use anyhow::{bail, ensure, Context, Result};
use regex::Regex;
use serde_json::Value;

const UNRELEASED: &str = "## [Unreleased]";

fn read(root: &Path, file: &str) -> Result<String> {
    // one line ending, whatever git made of the file
    Ok(std::fs::read_to_string(root.join(file))
        .with_context(|| file.to_string())?
        .replace("\r\n", "\n"))
}

pub fn current(root: &Path) -> Result<String> {
    let manifest = read(root, "Cargo.toml")?;
    let found = Regex::new(r#"(?m)^version = "(.+)"$"#)?.captures(&manifest);
    Ok(found.context("no version in Cargo.toml")?[1].to_string())
}

/// Every file gives the same version, and the changelog is ready for the next one.
pub fn check(root: &Path) -> Result<String> {
    let version = current(root)?;
    let web: Value = serde_json::from_str(&read(root, "web/package.json")?)?;
    ensure!(
        web["version"] == version,
        "web/package.json says {}, Cargo.toml {version}",
        web["version"]
    );
    let lock = read(root, "Cargo.lock")?;
    ensure!(
        lock.contains(&format!("name = \"omni\"\nversion = \"{version}\"\n")),
        "Cargo.lock is not up to date"
    );
    ensure!(
        read(root, "CHANGELOG.md")?.contains(UNRELEASED),
        "CHANGELOG.md has no Unreleased section"
    );
    Ok(version)
}

pub fn release(root: &Path, version: &str) -> Result<()> {
    let parts: Vec<_> = version.split('.').collect();
    if parts.len() != 3 || !parts.iter().all(|p| p.parse::<u32>().is_ok()) {
        bail!("expected <major>.<minor>.<patch>, not {version}");
    }
    let log = read(root, "CHANGELOG.md")?;
    ensure!(log.contains(UNRELEASED), "CHANGELOG.md has no Unreleased section");
    ensure!(
        !log.contains(&format!("## [{version}]")),
        "CHANGELOG.md already has a section for {version}"
    );
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    let day = now.format(time::macros::format_description!("[year]-[month]-[day]"))?;
    let log = log.replacen(UNRELEASED, &format!("{UNRELEASED}\n\n## [{version}] - {day}"), 1);

    let manifest = Regex::new(r#"(?m)^version = ".*"$"#)?
        .replacen(&read(root, "Cargo.toml")?, 1, format!("version = \"{version}\""))
        .into_owned();
    let mut web: Value = serde_json::from_str(&read(root, "web/package.json")?)?;
    web["version"] = version.into();
    std::fs::write(root.join("Cargo.toml"), manifest)?;
    std::fs::write(
        root.join("web/package.json"),
        serde_json::to_string_pretty(&web)? + "\n",
    )?;
    std::fs::write(root.join("CHANGELOG.md"), log)?;
    let updated = std::process::Command::new("cargo")
        .args(["update", "--workspace", "--offline"])
        .current_dir(root)
        .status()?;
    ensure!(updated.success(), "Cargo.lock could not be updated");
    println!("omni {version}: Cargo.toml, Cargo.lock, web/package.json, CHANGELOG.md");
    println!("next: commit as \"chore(release): v{version}\", merge the pull request, then push the tag v{version}");
    Ok(())
}

pub fn notes(root: &Path, version: &str) -> Result<String> {
    let log = read(root, "CHANGELOG.md")?;
    let title = format!("## [{version}]");
    let mut sections = log.split("\n## [").skip(1).map(|s| format!("## [{s}"));
    let section = sections
        .find(|s| s.starts_with(&title))
        .with_context(|| format!("no changelog section for {version}"))?;
    Ok(section
        .lines()
        .skip(1)
        .collect::<Vec<_>>()
        .join("\n")
        .trim()
        .to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_version_has_its_notes() {
        let d = tempfile::tempdir().unwrap();
        let log =
            "# Changelog\n\n## [Unreleased]\n\n## [1.1.0] - 2026-01-02\n\n- b\n\n## [1.0.0] - 2026-01-01\n\n- a\n";
        std::fs::write(d.path().join("CHANGELOG.md"), log.replace('\n', "\r\n")).unwrap();
        assert_eq!(notes(d.path(), "1.1.0").unwrap(), "- b");
        assert_eq!(notes(d.path(), "1.0.0").unwrap(), "- a");
        assert!(notes(d.path(), "1.0").is_err());
    }

    #[test]
    fn this_tree_agrees_on_its_version() {
        assert_eq!(check(crate::root()).unwrap(), env!("CARGO_PKG_VERSION"));
    }

    #[test]
    fn a_release_updates_every_file() {
        let d = tempfile::tempdir().unwrap();
        let put = |f: &str, t: &str| {
            let p = d.path().join(f);
            std::fs::create_dir_all(p.parent().unwrap()).unwrap();
            std::fs::write(p, t).unwrap();
        };
        put("Cargo.toml", "[package]\nname = \"omni\"\nversion = \"1.0.0\"\n");
        put(
            "Cargo.lock",
            "version = 4\n\n[[package]]\nname = \"omni\"\nversion = \"1.0.0\"\n",
        );
        put("src/lib.rs", "");
        put("web/package.json", "{\"name\": \"omni-web\", \"version\": \"1.0.0\"}");
        put("CHANGELOG.md", "# Changelog\n\n## [Unreleased]\n\n- new\n");
        release(d.path(), "1.2.0").unwrap();
        assert_eq!(check(d.path()).unwrap(), "1.2.0");
        assert_eq!(notes(d.path(), "1.2.0").unwrap(), "- new");
        assert!(release(d.path(), "1.2.0").is_err() && release(d.path(), "1.2").is_err());
    }
}
