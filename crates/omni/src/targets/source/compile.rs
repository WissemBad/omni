//! Runs studiomdl (StudioMDL-CE by default) inside the isolated sandbox mod.

use std::io::Read;
use std::path::Path;
use std::process::{Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::Result;

use crate::config::Config;
use crate::files;
use crate::progress::Cancel;
use crate::text::rx;
use crate::windows::{die_with_us, quiet};

#[derive(Clone, Debug, Default)]
pub struct Compiled {
    pub ok: bool,
    pub log: String,
    pub errors: Vec<String>,
    pub warnings: Vec<String>,
    pub timed_out: bool,
}

/// Isolated mod for studiomdl. GMod's own VPKs are mounted read-only so that `$includemodel` (e.g. the stock player
/// animations m_anm.mdl) can be resolved.
fn ensure_sandbox(cfg: &Config) -> std::io::Result<()> {
    let gm = files::slashes(&cfg.gmod.join("garrysmod"));
    // the staging addons are mounted too (after the sandbox itself), only so that a model viewer (hlmv -game
    // <sandbox>) finds the converted materials; studiomdl writes into the sandbox and never reads them.
    let addons: String = cfg
        .addon_dirs()
        .iter()
        .map(|d| format!("\t\t\tgame\t\t\t\"{}\"\n", files::slashes(d)))
        .collect();
    let text = format!(
        "\"GameInfo\"\n{{\n\tgame\t\"omni sandbox\"\n\ttitle\t\"omni\"\n\ttype\tsingleplayer_only\n\tFileSystem\n\t{{\n\
         \t\tSteamAppId\t4000\n\t\tSearchPaths\n\t\t{{\n\t\t\tgame+mod\t\t|gameinfo_path|.\n{addons}\
         \t\t\tgame\t\t\t\"{gm}/garrysmod.vpk\"\n\t\t\tgame\t\t\t\"{gm}/fallbacks.vpk\"\n\t\t}}\n\t}}\n}}\n"
    );
    match files::write_if_changed(&cfg.sandbox().join("gameinfo.txt"), &text) {
        // another worker holds it open; it writes the same content
        Err(_) if cfg.sandbox().join("gameinfo.txt").is_file() => Ok(()),
        r => r.map(|_| ()),
    }
}

rx!(rx_error, r"(?i)\bERROR\b");
rx!(rx_warning, r"WARNING:[^\n]*");

/// Warnings that say nothing useful (the last one: a prop bigger than the box of its idle sequence).
const HARMLESS: [&str; 5] = [
    "Collision building",
    "no any vertex animations",
    "fastest tracing",
    "2-dimensional geometry",
    "bounding box out of range",
];

/// Text that a process prints, read while it runs (a full pipe would block it).
fn collect(pipe: Option<impl Read + Send + 'static>) -> std::thread::JoinHandle<Vec<u8>> {
    std::thread::spawn(move || {
        let mut out = Vec::new();
        if let Some(mut p) = pipe {
            let _ = p.read_to_end(&mut out);
        }
        out
    })
}

/// Compile a `.qc`. Only a cancellation or a compiler that cannot be started is an error.
pub fn compile(qc: &Path, cfg: &Config, timeout: u64, cancel: &Cancel) -> Result<Compiled> {
    ensure_sandbox(cfg)?;
    let mut cmd = Command::new(&cfg.studiomdl);
    cmd.args(["-nop4", "-game"])
        .arg(cfg.sandbox())
        .arg(qc)
        .stdin(Stdio::null())
        .stdout(Stdio::piped())
        .stderr(Stdio::piped());
    if let Some(d) = qc.parent() {
        cmd.current_dir(d);
    }
    let mut child = quiet(&mut cmd)
        .spawn()
        .map_err(|e| anyhow::anyhow!("StudioMDL ne démarre pas ({}) : {e}", cfg.studiomdl.display()))?;
    die_with_us(&child);
    let (out, err) = (collect(child.stdout.take()), collect(child.stderr.take()));
    let start = Instant::now();
    let status = loop {
        if let Some(s) = child.try_wait()? {
            break Some(s);
        }
        let late = start.elapsed() > Duration::from_secs(timeout);
        if late || cancel.is_set() {
            let _ = child.kill();
            let _ = child.wait();
            cancel.check()?;
            break None;
        }
        std::thread::sleep(Duration::from_millis(15));
    };
    let Some(status) = status else {
        return Ok(Compiled {
            errors: vec![format!("studiomdl timed out after {timeout}s")],
            timed_out: true,
            ..Default::default()
        });
    };
    let text = |h: std::thread::JoinHandle<Vec<u8>>| {
        String::from_utf8_lossy(&h.join().unwrap_or_default()).replace("\r\n", "\n")
    };
    let log = text(out) + &text(err);
    // "WARNING: Error with convex elements of phys.smd, building single convex" is a warning (studiomdl recovers)
    let mut errors: Vec<String> = log
        .lines()
        .filter(|l| rx_error().is_match(l) && !l.trim_start().to_uppercase().starts_with("WARNING"))
        .map(|l| l.trim().to_string())
        .collect();
    let warnings = rx_warning()
        .find_iter(&log)
        .map(|m| m.as_str().trim().to_string())
        .filter(|w| !HARMLESS.iter().any(|h| w.contains(h)))
        .collect();
    let ok = status.success() && log.contains("Completed") && errors.is_empty();
    if !ok && errors.is_empty() && log.trim().is_empty() {
        // the process did not get to print anything: a DLL it needs is missing (Windows code 0xC0000135)
        errors.push(format!(
            "studiomdl n’a pas démarré (code {:#x}) : un fichier du compilateur manque à côté de {} (réinstalle-le \
             depuis la page Installation)",
            status.code().unwrap_or(-1) as u32,
            files::file_name(&cfg.studiomdl)
        ));
    }
    Ok(Compiled {
        ok,
        log,
        errors,
        warnings,
        timed_out: false,
    })
}
