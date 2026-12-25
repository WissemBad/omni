//! Hash-list name handling and game-safe path/identifier generation.

use std::collections::HashMap;
use std::io::{BufRead, BufReader};
use std::path::{Path, PathBuf};

use anyhow::Result;
use md5::{Digest, Md5};
use parking_lot::Mutex;
use rusqlite::Connection;

const STRIP_PREFIXES: [&str; 6] = [
    "_knt/",
    "_pro/",
    "_licensed/",
    "environment/geometry/",
    "environment/",
    "geometry/",
];

/// First 8 bytes (big endian) of the MD5 of the lower-case path.
fn path_md5(path: &str) -> u64 {
    let d = Md5::digest(path.to_lowercase().as_bytes());
    u64::from_be_bytes(d[..8].try_into().expect("16 bytes"))
}

/// Runtime resource id of a game path, 007 First Light flavour: the top byte is 0x01. Verified on the hash list.
pub fn ioi_hash(path: &str) -> u64 {
    (path_md5(path) & 0x00FF_FFFF_FFFF_FFFF) | (1 << 56)
}

/// The same id, Hitman 3 flavour (top byte 0x00).
pub fn ioi_hash_hm3(path: &str) -> u64 {
    path_md5(path) & 0x00FF_FFFF_FFFF_FFFF
}

pub fn slug(s: &str, maxlen: usize) -> String {
    let mut out = String::new();
    for c in s.to_lowercase().chars() {
        let c = if c.is_ascii_lowercase() || c.is_ascii_digit() {
            c
        } else {
            '_'
        };
        if c != '_' || !out.ends_with('_') {
            out.push(c);
        }
    }
    let t = out.trim_matches('_');
    let t = t[..t.len().min(maxlen)].trim_matches('_');
    if t.is_empty() {
        "x".into()
    } else {
        t.into()
    }
}

/// Parts of a game path: directories, container stem ('' when the path has no `?/` part), leaf stem.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct IoiPath {
    pub dirs: Vec<String>,
    pub container: String,
    pub leaf: String,
}

/// `[assembly:/a/b/c.wl2?/leaf.prim].prim` -> (['a','b'], 'c', 'leaf').
pub fn parse_ioi(name: &str) -> IoiPath {
    let mut n = name.trim();
    if let Some(rest) = n.trim_start_matches(['[', '(']).strip_prefix("assembly:/") {
        n = rest;
    }
    // "].prim" at the end, "](hint).ext" anywhere
    if let Some(i) = n.rfind("].") {
        let e = &n[i + 2..];
        if !e.is_empty() && e.bytes().all(|c| c.is_ascii_lowercase() || c.is_ascii_digit()) {
            n = &n[..i];
        }
    }
    if let Some(i) = n.find("](") {
        n = &n[..i];
    }
    let n = n.trim_end_matches(']');
    let (left, inner) = n.split_once("?/").unwrap_or((n, ""));
    let mut parts: Vec<&str> = left.split('/').filter(|p| !p.is_empty()).collect();
    let file = parts.pop().unwrap_or("");
    let stem = |s: &str| s.split('.').next().unwrap_or("").to_string();
    let (container, leaf) = if inner.is_empty() {
        (String::new(), stem(file))
    } else {
        (stem(file), stem(inner))
    };
    let joined = parts.join("/") + "/";
    let mut j = joined.as_str();
    for pre in STRIP_PREFIXES {
        while let Some(r) = j.strip_prefix(pre) {
            j = r;
        }
    }
    IoiPath {
        dirs: j.split('/').filter(|p| !p.is_empty()).map(String::from).collect(),
        container,
        leaf,
    }
}

type Entry = Option<(String, String)>;

#[derive(Default)]
struct State {
    db: Option<Connection>,
    /// A conversion asks for the same names thousands of times.
    memo: HashMap<u64, Entry>,
}

/// hash -> (type, game path) lookup, backed by a SQLite cache built once from `hash_list.txt`.
pub struct Names {
    hash_list: PathBuf,
    pub db_path: PathBuf,
    state: Mutex<State>,
}

impl Names {
    pub fn new(hash_list: PathBuf, db_path: PathBuf) -> Names {
        Names {
            hash_list,
            db_path,
            state: Mutex::default(),
        }
    }

    /// Release the database file (it is about to be replaced) without deleting it.
    pub fn close(&self) {
        *self.state.lock() = State::default();
    }

    /// Changes when the names database is rebuilt: lists named from it must be rebuilt too.
    pub fn signature(&self) -> i64 {
        crate::files::mtime_ns(&self.db_path)
    }

    fn open(&self) -> Result<Connection> {
        let fresh = !self.db_path.exists();
        if fresh && !self.hash_list.exists() {
            // not set up yet: no names, nothing written to disk
            let db = Connection::open_in_memory()?;
            db.execute_batch("CREATE TABLE names(h INTEGER PRIMARY KEY, t TEXT, n TEXT)")?;
            return Ok(db);
        }
        if fresh || !self.complete() {
            // a missing database, or a build that was killed halfway
            if let Some(d) = self.db_path.parent() {
                std::fs::create_dir_all(d)?;
            }
            let tmp = crate::files::scratch(&self.db_path);
            let built = self.build(&tmp).and_then(|_| {
                crate::files::remove_file(&self.db_path)?;
                Ok(std::fs::rename(&tmp, &self.db_path)?) // the database exists only once it is complete
            });
            if let Err(e) = built {
                let _ = std::fs::remove_file(&tmp);
                if !self.complete() {
                    return Err(e); // else another process finished first: use its file
                }
            }
        }
        Ok(Connection::open(&self.db_path)?)
    }

    fn complete(&self) -> bool {
        Connection::open(&self.db_path)
            .and_then(|db| db.query_row("SELECT 1 FROM names LIMIT 1", [], |_| Ok(())))
            .is_ok()
    }

    fn build(&self, to: &Path) -> Result<()> {
        let mut db = Connection::open(to)?;
        db.execute_batch(
            "PRAGMA synchronous=OFF; PRAGMA journal_mode=OFF; DROP TABLE IF EXISTS names; \
             CREATE TABLE names(h INTEGER PRIMARY KEY, t TEXT, n TEXT)",
        )?;
        let tx = db.transaction()?;
        {
            let mut ins = tx.prepare("INSERT OR REPLACE INTO names VALUES(?,?,?)")?;
            let mut r = BufReader::with_capacity(1 << 20, std::fs::File::open(&self.hash_list)?);
            let mut raw = Vec::new();
            loop {
                raw.clear();
                if r.read_until(b'\n', &mut raw)? == 0 {
                    break;
                }
                let line = String::from_utf8_lossy(&raw);
                if let Some((h, t, n)) = parse_line(&line) {
                    ins.execute((h as i64, t, n))?;
                }
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn with<T>(&self, f: impl FnOnce(&Connection, &mut HashMap<u64, Entry>) -> T) -> Option<T> {
        let mut s = self.state.lock();
        if s.db.is_none() {
            match self.open() {
                Ok(db) => s.db = Some(db),
                Err(e) => {
                    log::warn!("names database: {e:#}");
                    return None;
                }
            }
        }
        let State { db, memo } = &mut *s;
        if memo.len() >= 500_000 {
            memo.clear();
        }
        db.as_ref().map(|db| f(db, memo))
    }

    pub fn get(&self, h: u64) -> Entry {
        self.with(|db, memo| {
            if let Some(e) = memo.get(&h) {
                return e.clone();
            }
            // the ids of the database are signed 64-bit
            let e = db
                .prepare_cached("SELECT t,n FROM names WHERE h=?")
                .and_then(|mut q| q.query_row([h as i64], |r| Ok((r.get(0)?, r.get(1)?))))
                .ok();
            memo.insert(h, e.clone());
            e
        })
        .flatten()
    }

    /// Load the names of many hashes with a few queries instead of one per hash.
    pub fn prefetch(&self, hashes: &[u64]) {
        self.with(|db, memo| {
            let todo: Vec<u64> = hashes.iter().copied().filter(|h| !memo.contains_key(h)).collect();
            for chunk in todo.chunks(20_000) {
                // numbers only: nothing to quote
                let list: Vec<String> = chunk.iter().map(|h| (*h as i64).to_string()).collect();
                let sql = format!("SELECT h,t,n FROM names WHERE h IN ({})", list.join(","));
                let rows = db.prepare(&sql).and_then(|mut q| {
                    q.query_map([], |r| Ok((r.get::<_, i64>(0)? as u64, (r.get(1)?, r.get(2)?))))?
                        .collect::<rusqlite::Result<HashMap<u64, (String, String)>>>()
                });
                let Ok(mut rows) = rows else { return };
                for h in chunk {
                    memo.insert(*h, rows.remove(h));
                }
            }
        });
    }

    /// Game path of a resource, '' when unknown.
    pub fn name(&self, h: u64) -> String {
        self.get(h).map(|e| e.1).unwrap_or_default()
    }

    pub fn type_of(&self, h: u64) -> String {
        self.get(h).map(|e| e.0).unwrap_or_default()
    }
}

/// `0123456789ABCDEF.PRIM,[assembly:/...]` -> (hash, type, path)
fn parse_line(line: &str) -> Option<(u64, &str, &str)> {
    if line.len() < 20 || line.starts_with('#') {
        return None;
    }
    let h = u64::from_str_radix(line.get(..16)?, 16).ok()?;
    let rest = line.get(17..)?;
    let (t, n) = rest.split_once(',')?;
    Some((h, t, n.trim()))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn slugs() {
        for (s, n, want) in [
            ("Chaise (bois) n°2", 48, "chaise_bois_n_2"),
            ("__A--b__", 48, "a_b"),
            ("", 48, "x"),
            ("abcdef_ghi", 7, "abcdef"),
        ] {
            assert_eq!(slug(s, n), want);
        }
    }

    #[test]
    fn game_paths() {
        let p = parse_ioi("[assembly:/_pro/environment/geometry/props/crate.wl2?/crate_a.prim].pc_prim");
        assert_eq!(p.dirs, ["props"]);
        assert_eq!((p.container.as_str(), p.leaf.as_str()), ("crate", "crate_a"));
        let p = parse_ioi("[assembly:/_pro/environment/textures/crate.texture?/diffuse_a.tex](ascolormap).pc_tex");
        assert_eq!((p.dirs.join("/").as_str(), p.leaf.as_str()), ("textures", "diffuse_a"));
        assert_eq!(parse_ioi("a/b/c.prim").leaf, "c");
    }

    #[test]
    fn names_come_from_the_hash_list() {
        let d = tempfile::tempdir().unwrap();
        let list = d.path().join("hash_list.txt");
        std::fs::write(
            &list,
            "# x\n8011223344556601.PRIM,[assembly:/a.prim].pc_prim\nshort\nzz11223344556601.PRIM,x\n",
        )
        .unwrap();
        let n = Names::new(list, d.path().join("n.sqlite"));
        assert_eq!(n.name(0x8011_2233_4455_6601), "[assembly:/a.prim].pc_prim");
        assert_eq!(n.type_of(0x8011_2233_4455_6601), "PRIM");
        n.prefetch(&[1, 2, 0x8011_2233_4455_6601]);
        assert_eq!(n.name(1), "");
        assert_eq!(crate::files::children(d.path()).len(), 2);
    }
}
