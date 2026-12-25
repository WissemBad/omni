//! The key that signs the releases (ed25519). Its file holds the 32 secret bytes in hexadecimal.

use std::path::Path;

use anyhow::{anyhow, bail, ensure, Context, Result};
use omni_formats::sign as ed25519;
use regex::Regex;

fn hex(bytes: &[u8]) -> String {
    bytes.iter().map(|b| format!("{b:02x}")).collect()
}

fn secret(file: &Path) -> Result<Vec<u8>> {
    let text = std::fs::read_to_string(file).with_context(|| file.display().to_string())?;
    let text = text.trim();
    // the content of the file never goes in a message
    let wrong = || anyhow!("{}: 64 hexadecimal digits expected", file.display());
    ensure!(text.len() == 64 && text.is_ascii(), wrong());
    (0..64)
        .step_by(2)
        .map(|i| u8::from_str_radix(&text[i..i + 2], 16).map_err(|_| wrong()))
        .collect()
}

pub fn generate(file: &Path) -> Result<String> {
    if file.exists() {
        bail!("{} exists: a release key is never overwritten", file.display());
    }
    if let Some(d) = file.parent() {
        std::fs::create_dir_all(d)?;
    }
    let mut seed = [0u8; 32];
    getrandom::fill(&mut seed).map_err(|e| anyhow!("{e}"))?;
    std::fs::write(file, hex(&seed) + "\n")?;
    public(file)
}

pub fn public(file: &Path) -> Result<String> {
    Ok(hex(&ed25519::public_key(&secret(file)?).map_err(|e| anyhow!(e))?))
}

/// The key omni trusts.
fn trusted(root: &Path) -> Result<String> {
    let source = std::fs::read_to_string(root.join("crates/omni/src/update.rs"))?;
    let found = Regex::new(r#"const RELEASE_KEY: &str = "([0-9a-f]{64})""#)?.captures(&source);
    Ok(found.context("RELEASE_KEY not found in crates/omni/src/update.rs")?[1].to_string())
}

pub fn check(root: &Path, file: &Path) -> Result<()> {
    ensure!(
        public(file)? == trusted(root)?,
        "this key is not the RELEASE_KEY of crates/omni/src/update.rs"
    );
    Ok(())
}

pub fn sign(key: &Path, file: &Path) -> Result<()> {
    let signature = ed25519::sign(&secret(key)?, &std::fs::read(file)?).map_err(|e| anyhow!(e))?;
    let mut name = file.as_os_str().to_owned();
    name.push(".sig");
    std::fs::write(name, hex(&signature) + "\n")?;
    Ok(())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_signature_is_the_one_omni_checks() {
        let d = tempfile::tempdir().unwrap();
        let (key, sums) = (d.path().join("release.key"), d.path().join("SHA256SUMS.txt"));
        let public = generate(&key).unwrap();
        assert!(generate(&key).is_err());
        assert_eq!(public.len(), 64);
        assert!(check(crate::root(), &key).is_err());
        std::fs::write(&sums, "sums").unwrap();
        sign(&key, &sums).unwrap();
        let bytes = |s: &str| -> Vec<u8> {
            (0..s.len())
                .step_by(2)
                .map(|i| u8::from_str_radix(&s[i..i + 2], 16).unwrap())
                .collect()
        };
        let signature = std::fs::read_to_string(d.path().join("SHA256SUMS.txt.sig")).unwrap();
        assert!(ed25519::verify(&bytes(&public), b"sums", &bytes(signature.trim())));
    }

    #[test]
    fn a_damaged_key_is_refused_without_being_shown() {
        let d = tempfile::tempdir().unwrap();
        let key = d.path().join("k");
        std::fs::write(&key, "zz".repeat(32)).unwrap();
        assert!(!public(&key).unwrap_err().to_string().contains("zz"));
    }
}
