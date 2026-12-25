//! File helpers shared by every module: atomic writes, JSON files, sorted listings, a cross-process lock.

use std::io::{self, Write};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{Duration, Instant, SystemTime};

use serde::Serialize;
use serde_json::{json, Value};

static SCRATCH: AtomicU64 = AtomicU64::new(0);

/// `<path>.<pid>.<n>.tmp`: a scratch name next to `path` that no other thread or process uses.
pub fn scratch(path: &Path) -> PathBuf {
    let n = SCRATCH.fetch_add(1, Ordering::Relaxed);
    with_suffix(path, &format!(".{}.{n}.tmp", std::process::id()))
}

/// `path` with `suffix` added after its whole name (`a.vtf` + `.part` = `a.vtf.part`).
pub fn with_suffix(path: &Path, suffix: &str) -> PathBuf {
    let mut s = path.as_os_str().to_os_string();
    s.push(suffix);
    PathBuf::from(s)
}

/// Write a file so that readers see the old content or the new one, never half of it. Creates the folders.
pub fn write(path: &Path, data: impl AsRef<[u8]>) -> io::Result<()> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let tmp = scratch(path);
    let r = std::fs::write(&tmp, data).and_then(|_| std::fs::rename(&tmp, path));
    if r.is_err() {
        let _ = std::fs::remove_file(&tmp);
    }
    r
}

/// Only writes when the content differs (keeps the modification time of an unchanged file). True when written.
pub fn write_if_changed(path: &Path, data: impl AsRef<[u8]>) -> io::Result<bool> {
    let data = data.as_ref();
    if std::fs::read(path).is_ok_and(|old| old == data) {
        return Ok(false);
    }
    write(path, data).map(|_| true)
}

pub fn remove_file(path: &Path) -> io::Result<()> {
    match std::fs::remove_file(path) {
        Err(e) if e.kind() != io::ErrorKind::NotFound => Err(e),
        _ => Ok(()),
    }
}

pub fn read_json(path: &Path) -> Option<Value> {
    serde_json::from_slice(&std::fs::read(path).ok()?).ok()
}

/// One-space indentation, as every JSON file of the Omni folder.
pub fn json_text(value: &impl Serialize) -> String {
    let mut out = Vec::new();
    let fmt = serde_json::ser::PrettyFormatter::with_indent(b" ");
    let mut ser = serde_json::Serializer::with_formatter(&mut out, fmt);
    value.serialize(&mut ser).expect("a JSON value serialises");
    String::from_utf8(out).expect("JSON is UTF-8")
}

pub fn write_json(path: &Path, value: &impl Serialize) -> io::Result<()> {
    write(path, json_text(value))
}

/// Entries of a folder sorted by name (empty when it cannot be read).
pub fn children(dir: &Path) -> Vec<PathBuf> {
    let mut out: Vec<PathBuf> = std::fs::read_dir(dir)
        .map(|r| r.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    out.sort();
    out
}

/// Every file under `dir`, sorted, without following links to folders.
pub fn walk(dir: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut todo = vec![dir.to_path_buf()];
    while let Some(d) = todo.pop() {
        let Ok(rd) = std::fs::read_dir(&d) else {
            continue;
        };
        for e in rd.flatten() {
            match e.file_type() {
                Ok(t) if t.is_dir() => todo.push(e.path()),
                Ok(t) if t.is_file() || t.is_symlink() => out.push(e.path()),
                _ => {}
            }
        }
    }
    out.sort();
    out
}

/// `rel` below `root`, or `None` when it leads out of it.
pub fn within(root: &Path, rel: &str) -> Option<PathBuf> {
    let inside = Path::new(rel)
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)));
    // a drive or a stream name is a plain component for the systems that have neither
    (inside && !rel.is_empty() && !rel.contains([':', '\0'])).then(|| root.join(rel))
}

/// Absolute path without links nor `..`, in the form people write (`C:\x`, not `\\?\C:\x`).
pub fn resolve(path: &Path) -> PathBuf {
    let p = path
        .canonicalize()
        .or_else(|_| std::path::absolute(path))
        .unwrap_or_else(|_| path.into());
    let text = p.to_string_lossy();
    match text.strip_prefix(r"\\?\") {
        Some(t) => PathBuf::from(t.strip_prefix("UNC\\").map_or(t.to_string(), |t| format!(r"\\{t}"))),
        None => p,
    }
}

/// `path` relative to `base` with `/` separators, as stored in indexes and shown in the interface.
pub fn rel(path: &Path, base: &Path) -> String {
    slashes(path.strip_prefix(base).unwrap_or(path))
}

pub fn slashes(path: &Path) -> String {
    path.to_string_lossy().replace('\\', "/")
}

pub fn file_name(path: &Path) -> String {
    path.file_name()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

pub fn stem(path: &Path) -> String {
    path.file_stem()
        .map(|n| n.to_string_lossy().into_owned())
        .unwrap_or_default()
}

/// Lower-case extension with its dot (`.vtf`), or an empty string.
pub fn ext(path: &Path) -> String {
    path.extension()
        .map(|e| format!(".{}", e.to_string_lossy().to_lowercase()))
        .unwrap_or_default()
}

pub fn size(path: &Path) -> u64 {
    std::fs::metadata(path).map(|m| m.len()).unwrap_or(0)
}

/// Modification time in nanoseconds since 1970 (0 when unknown): the stamp that caches compare.
pub fn mtime_ns(path: &Path) -> i64 {
    mtime(path)
        .and_then(|t| t.duration_since(SystemTime::UNIX_EPOCH).ok())
        .map(|d| d.as_nanos() as i64)
        .unwrap_or(0)
}

/// Name, size and date of each file: changes when one of them does.
pub fn signature(list: &[PathBuf]) -> Value {
    list.iter()
        .map(|p| json!([file_name(p), size(p), mtime_ns(p)]))
        .collect()
}

pub fn mtime(path: &Path) -> Option<SystemTime> {
    std::fs::metadata(path).ok()?.modified().ok()
}

pub fn seconds(t: SystemTime) -> f64 {
    t.duration_since(SystemTime::UNIX_EPOCH)
        .map(|d| d.as_secs_f64())
        .unwrap_or(0.0)
}

pub fn now() -> f64 {
    seconds(SystemTime::now())
}

/// Holds `path` (created exclusively) until dropped: several omni processes update one shared file.
pub struct FileLock {
    path: PathBuf,
    held: bool,
}

impl FileLock {
    /// A lock older than two minutes was left by a dead process and is taken over; after one minute of waiting the
    /// caller goes on anyway (a lock is never worth a failed build).
    pub fn hold(path: &Path) -> FileLock {
        Self::hold_for(path, Duration::from_secs(60), Duration::from_secs(120))
    }

    pub fn hold_for(path: &Path, timeout: Duration, stale: Duration) -> FileLock {
        if let Some(d) = path.parent() {
            let _ = std::fs::create_dir_all(d);
        }
        let start = Instant::now();
        let mut held = false;
        loop {
            match std::fs::OpenOptions::new().write(true).create_new(true).open(path) {
                Ok(mut f) => {
                    let _ = write!(f, "{}", std::process::id());
                    held = true;
                    break;
                }
                Err(e) if e.kind() == io::ErrorKind::AlreadyExists => {
                    let old = mtime(path).and_then(|t| t.elapsed().ok());
                    if old.is_some_and(|a| a > stale) {
                        let _ = std::fs::remove_file(path);
                        continue;
                    }
                }
                // Windows: the lock file is being deleted by its owner
                Err(e) if e.kind() == io::ErrorKind::PermissionDenied => {}
                Err(_) => break,
            }
            if start.elapsed() > timeout {
                break;
            }
            std::thread::sleep(Duration::from_millis(20));
        }
        FileLock {
            path: path.to_path_buf(),
            held,
        }
    }
}

impl Drop for FileLock {
    fn drop(&mut self) {
        if self.held {
            let _ = std::fs::remove_file(&self.path);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn atomic_write_and_unchanged_content() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("a/b.txt");
        assert!(write_if_changed(&f, "x").unwrap());
        assert!(!write_if_changed(&f, "x").unwrap());
        assert_eq!(std::fs::read(&f).unwrap(), b"x");
        assert_eq!(children(&d.path().join("a")).len(), 1, "no scratch left");
    }

    #[test]
    fn a_stale_lock_is_taken_over() {
        let d = tempfile::tempdir().unwrap();
        let p = d.path().join("x.lock");
        std::fs::write(&p, "").unwrap();
        std::thread::sleep(Duration::from_millis(30));
        let l = FileLock::hold_for(&p, Duration::from_secs(5), Duration::from_millis(10));
        assert!(l.held);
        let second = FileLock::hold_for(&p, Duration::from_millis(50), Duration::from_secs(60));
        assert!(!second.held, "a live lock is respected, then the caller goes on");
        drop(second);
        assert!(p.exists());
        drop(l);
        assert!(!p.exists());
    }

    #[test]
    fn json_files_use_one_space() {
        assert_eq!(json_text(&serde_json::json!({"a": [1]})), "{\n \"a\": [\n  1\n ]\n}");
    }
}
