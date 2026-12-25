//! The few downloads omni makes, all anonymous: names, tools, updates.

use std::io::Read;
use std::path::Path;
use std::time::Duration;

use anyhow::{bail, Result};
use sha2::{Digest, Sha256};
use ureq::tls::{RootCerts, TlsConfig};

use crate::files;
use crate::progress::{Cancel, Count};

/// The server answered, with an error.
#[derive(Debug)]
pub struct Status(pub u16);

impl std::fmt::Display for Status {
    fn fmt(&self, f: &mut std::fmt::Formatter) -> std::fmt::Result {
        write!(f, "HTTP {}", self.0)
    }
}
impl std::error::Error for Status {}

pub struct Answer {
    pub total: u64,
    pub body: Box<dyn Read>,
}

pub const GITHUB_JSON: &str = "application/vnd.github+json";

pub fn get(url: &str, accept: &str, wait: u64) -> Result<Answer> {
    #[cfg(test)]
    if let Some(r) = fake::answer(url) {
        return r;
    }
    let agent = ureq::Agent::config_builder()
        .timeout_connect(Some(Duration::from_secs(wait)))
        .timeout_recv_response(Some(Duration::from_secs(wait)))
        // the certificates of the system: an antivirus or a company proxy may add its own
        .tls_config(TlsConfig::builder().root_certs(RootCerts::PlatformVerifier).build())
        .user_agent(format!("omni/{}", crate::VERSION))
        .build()
        .new_agent();
    let mut req = agent.get(url);
    if !accept.is_empty() {
        req = req
            .header("Accept", accept)
            .header("X-GitHub-Api-Version", "2022-11-28");
    }
    let r = match req.call() {
        Ok(r) => r,
        Err(ureq::Error::StatusCode(c)) => bail!(Status(c)),
        Err(e) => return Err(e.into()),
    };
    let total = r
        .headers()
        .get("content-length")
        .and_then(|v| v.to_str().ok()?.parse().ok())
        .unwrap_or(0);
    Ok(Answer {
        total,
        body: Box::new(r.into_body().into_reader()),
    })
}

/// A small answer in memory.
pub fn bytes(url: &str, accept: &str, wait: u64) -> Result<Vec<u8>> {
    let mut out = Vec::new();
    get(url, accept, wait)?.body.take(32 << 20).read_to_end(&mut out)?;
    Ok(out)
}

/// Download to `dest` (atomic: nothing is left of a cancelled, failed or refused download). `sha256` is the expected
/// sum, `refused` the error when it differs.
pub fn download(
    url: &str,
    accept: &str,
    dest: &Path,
    sha256: &str,
    count: Count,
    cancel: &Cancel,
    refused: impl FnOnce(&str) -> String,
) -> Result<()> {
    if let Some(d) = dest.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = files::with_suffix(dest, ".part");
    let r = (|| -> Result<String> {
        let mut a = get(url, accept, 60)?;
        let mut f = std::fs::File::create(&tmp)?;
        let (mut h, mut done, mut buf) = (Sha256::new(), 0u64, vec![0u8; 1 << 20]);
        loop {
            cancel.check()?;
            let n = a.body.read(&mut buf)?;
            if n == 0 {
                break;
            }
            std::io::Write::write_all(&mut f, &buf[..n])?;
            h.update(&buf[..n]);
            done += n as u64;
            count(done, a.total);
        }
        Ok(hex(&h.finalize()))
    })()
    .and_then(|got| {
        if !sha256.is_empty() && got != sha256 {
            bail!(refused(&got));
        }
        Ok(std::fs::rename(&tmp, dest)?)
    });
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

pub fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

pub fn unhex(s: &str) -> Option<Vec<u8>> {
    if !s.len().is_multiple_of(2) || !s.is_ascii() {
        return None;
    }
    (0..s.len())
        .step_by(2)
        .map(|i| u8::from_str_radix(&s[i..i + 2], 16).ok())
        .collect()
}

pub fn sha256(b: &[u8]) -> String {
    hex(&Sha256::digest(b))
}

/// Pages served to the tests of the current thread instead of the network.
#[cfg(test)]
pub mod fake {
    use super::*;
    use std::cell::RefCell;
    use std::collections::HashMap;

    thread_local! {
        static PAGES: RefCell<Option<HashMap<String, Vec<u8>>>> = const { RefCell::new(None) };
        static SEEN: RefCell<Vec<String>> = const { RefCell::new(Vec::new()) };
    }

    pub fn serve(url: &str, body: impl Into<Vec<u8>>) {
        PAGES.with_borrow_mut(|p| {
            p.get_or_insert_default().insert(url.into(), body.into());
        });
    }

    pub fn seen() -> Vec<String> {
        SEEN.with_borrow(|s| s.clone())
    }

    pub(super) fn answer(url: &str) -> Option<Result<Answer>> {
        SEEN.with_borrow_mut(|s| s.push(url.into()));
        // no test goes to the network: an unknown page is one that does not exist
        let page = PAGES.with_borrow(|p| p.as_ref().and_then(|p| p.get(url).cloned()));
        Some(match page {
            Some(b) => Ok(Answer {
                total: b.len() as u64,
                body: Box::new(std::io::Cursor::new(b)),
            }),
            None => Err(Status(404).into()),
        })
    }
}
