//! Log file and crash capture. The application has no console: without this, every error and panic disappears.
//! [`setup`] writes `<workspace>/logs/omni.log` (rotating) and turns panics into log records with their backtrace.

use std::fs::{File, OpenOptions};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::sync::OnceLock;

use log::{Level, LevelFilter, Log, Metadata, Record};
use parking_lot::Mutex;

use crate::{config, files};

const MAX: u64 = 2_000_000;
const KEEP: usize = 4;

struct Logger {
    path: PathBuf,
    file: Mutex<Option<(File, u64)>>,
    console: bool,
}

static STATE: OnceLock<&'static Logger> = OnceLock::new();

/// `2026-12-25 10:11:12,345`, local time.
fn moment() -> String {
    let t = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    format!(
        "{:04}-{:02}-{:02} {:02}:{:02}:{:02},{:03}",
        t.year(),
        u8::from(t.month()),
        t.day(),
        t.hour(),
        t.minute(),
        t.second(),
        t.millisecond()
    )
}

impl Logger {
    fn line(&self, text: &str) {
        if self.console {
            eprintln!("{text}");
        }
        let mut f = self.file.lock();
        if f.as_ref().is_some_and(|(_, n)| *n > MAX) {
            *f = None; // a renamed file must not stay open on Windows
            rotate(&self.path);
        }
        if f.is_none() {
            let _ = std::fs::create_dir_all(self.path.parent().unwrap_or(Path::new(".")));
            let Ok(file) = OpenOptions::new().create(true).append(true).open(&self.path) else {
                return;
            };
            let n = file.metadata().map(|m| m.len()).unwrap_or(0);
            *f = Some((file, n));
        }
        if let Some((file, n)) = f.as_mut() {
            if writeln!(file, "{text}").is_ok() {
                *n += text.len() as u64 + 1;
            }
        }
    }
}

fn rotate(path: &Path) {
    let name = |i: usize| files::with_suffix(path, &format!(".{i}"));
    let _ = std::fs::remove_file(name(KEEP));
    for i in (1..KEEP).rev() {
        let _ = std::fs::rename(name(i), name(i + 1));
    }
    let _ = std::fs::rename(path, name(1));
}

impl Log for Logger {
    fn enabled(&self, m: &Metadata) -> bool {
        // the libraries only report what needs attention
        m.level() <= Level::Warn || (m.target().starts_with("omni") && m.level() <= Level::Info)
    }
    fn log(&self, r: &Record) {
        if self.enabled(r.metadata()) {
            let level = match r.level() {
                Level::Warn => "WARNING",
                Level::Error => "ERROR",
                Level::Info => "INFO",
                _ => "DEBUG",
            };
            self.line(&format!("{} {level:<7} {}: {}", moment(), r.target(), r.args()));
        }
    }
    fn flush(&self) {}
}

/// Start logging; calling it again does nothing.
pub fn setup(console: bool) -> PathBuf {
    let logger = STATE.get_or_init(|| {
        let l: &'static Logger = Box::leak(Box::new(Logger {
            path: config::get().logs().join("omni.log"),
            file: Mutex::new(None),
            console,
        }));
        let _ = log::set_logger(l);
        log::set_max_level(LevelFilter::Info);
        let before = std::panic::take_hook();
        std::panic::set_hook(Box::new(move |info| {
            log::error!(target: "omni", "panic: {info}\n{}", std::backtrace::Backtrace::force_capture());
            before(info);
        }));
        log::info!(target: "omni", "log started (omni {})", crate::VERSION);
        l
    });
    logger.path.clone()
}

/// The last lines of the log.
pub fn tail(lines: usize) -> String {
    let path = STATE
        .get()
        .map(|l| l.path.clone())
        .unwrap_or_else(|| config::get().logs().join("omni.log"));
    let text = String::from_utf8_lossy(&std::fs::read(path).unwrap_or_default()).into_owned();
    let all: Vec<&str> = text.lines().collect();
    all[all.len().saturating_sub(lines)..].join("\n")
}

/// `20261225-154210`: local date and time for a file name.
pub fn stamp() -> String {
    let now = time::OffsetDateTime::now_local().unwrap_or_else(|_| time::OffsetDateTime::now_utc());
    let format = time::macros::format_description!("[year][month][day]-[hour][minute][second]");
    now.format(&format).unwrap_or_default()
}

/// Run `f`; a panic (a file a decoder could not handle) becomes an error, so that one item never stops a batch.
pub fn guarded<T>(what: &str, f: impl FnOnce() -> anyhow::Result<T>) -> anyhow::Result<T> {
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(f)) {
        Ok(r) => r,
        Err(p) => {
            let why = p
                .downcast_ref::<String>()
                .cloned()
                .or_else(|| p.downcast_ref::<&str>().map(|s| s.to_string()))
                .unwrap_or_else(|| "panic".into());
            Err(anyhow::anyhow!("{what} : erreur interne ({why})"))
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn rotation_keeps_four_files() {
        let d = tempfile::tempdir().unwrap();
        let l = Logger {
            path: d.path().join("omni.log"),
            file: Mutex::new(None),
            console: false,
        };
        let big = "x".repeat(MAX as usize + 1);
        for _ in 0..7 {
            l.line(&big);
        }
        assert_eq!(files::children(d.path()).len(), KEEP + 1);
    }

    #[test]
    fn a_panic_becomes_an_error() {
        let e = guarded::<()>("x.prim", || panic!("bad {}", 1)).unwrap_err();
        assert_eq!(e.to_string(), "x.prim : erreur interne (bad 1)");
    }
}
