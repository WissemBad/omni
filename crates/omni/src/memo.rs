//! Persistent memo of expensive, deterministic results (convex decompositions, template resolutions...).
//!
//! One SQLite file per memo in `<workspace>/cache` (WAL: readers never wait for a writer), kept between sessions. A
//! memo is an optimisation only: any error reading or writing it is ignored and the caller computes the value again.
//! Keys must contain everything the value depends on (input bytes, parameters, a version that is bumped when the code
//! producing the value changes).

use std::collections::HashMap;
use std::hash::Hash;
use std::path::PathBuf;
use std::sync::Arc;

use blake2::digest::consts::U20;
use blake2::{Blake2b, Digest};
use parking_lot::Mutex;
use rusqlite::Connection;

use crate::config;

pub struct Key(Blake2b<U20>);

impl Key {
    pub fn with(mut self, part: impl AsRef<[u8]>) -> Self {
        let p = part.as_ref();
        self.0.update((p.len() as u64).to_le_bytes());
        self.0.update(p);
        self
    }
    pub fn finish(self) -> String {
        self.0.finalize().iter().map(|b| format!("{b:02x}")).collect()
    }
}

struct State {
    path: PathBuf,
    db: Option<Connection>,
    mem: HashMap<String, Arc<Vec<u8>>>,
}

pub struct DiskMemo {
    name: &'static str,
    version: &'static str,
    state: Mutex<Option<State>>,
}

impl DiskMemo {
    pub const fn new(name: &'static str, version: &'static str) -> DiskMemo {
        DiskMemo {
            name,
            version,
            state: Mutex::new(None),
        }
    }

    pub fn key(&self) -> Key {
        Key(Blake2b::new()).with(self.name).with(self.version)
    }

    fn with<T>(&self, f: impl FnOnce(&mut State) -> Option<T>) -> Option<T> {
        if std::env::var_os("OMNI_MEMO").is_some_and(|v| v == "0") {
            return None;
        }
        // ".v2": the files of omni 1.x held Python objects
        let path = config::get().cache().join(format!("memo_{}.v2.sqlite", self.name));
        let mut s = self.state.lock();
        if s.as_ref().is_none_or(|s| s.path != path) {
            *s = Some(State {
                db: open(&path).map_err(|e| log::debug!("memo {}: {e}", self.name)).ok(),
                path,
                mem: HashMap::new(),
            });
        }
        s.as_mut().and_then(f)
    }

    pub fn get(&self, key: &str) -> Option<Arc<Vec<u8>>> {
        self.with(|s| {
            if let Some(v) = s.mem.get(key) {
                return Some(v.clone());
            }
            let v: Vec<u8> =
                s.db.as_ref()?
                    .prepare_cached("SELECT v FROM memo WHERE k = ?")
                    .and_then(|mut q| q.query_row([key], |r| r.get(0)))
                    .ok()?;
            let v = Arc::new(v);
            s.mem.insert(key.into(), v.clone());
            Some(v)
        })
    }

    pub fn put(&self, key: &str, value: Vec<u8>) {
        self.with(|s| {
            let v = Arc::new(value);
            if let Some(db) = &s.db {
                let r = db
                    .prepare_cached("INSERT OR REPLACE INTO memo VALUES (?, ?)")
                    .and_then(|mut q| q.execute((key, v.as_slice())));
                if let Err(e) = r {
                    log::debug!("memo {} write: {e}", self.name);
                }
            }
            s.mem.insert(key.into(), v);
            Some(())
        });
    }

    /// Release the file (a data reset is about to delete it).
    pub fn close(&self) {
        *self.state.lock() = None;
    }
}

fn open(path: &std::path::Path) -> anyhow::Result<Connection> {
    if let Some(d) = path.parent() {
        std::fs::create_dir_all(d)?;
    }
    let db = Connection::open(path)?;
    db.busy_timeout(std::time::Duration::from_secs(30))?;
    db.execute_batch(
        "PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL; \
         CREATE TABLE IF NOT EXISTS memo (k TEXT PRIMARY KEY, v BLOB)",
    )?;
    Ok(db)
}

/// In-memory cache of values computed once per key; emptied when it holds `limit` entries.
pub struct Memo<K, V> {
    map: Mutex<HashMap<K, V>>,
    limit: usize,
}

impl<K: Eq + Hash + Clone, V: Clone> Memo<K, V> {
    pub fn new(limit: usize) -> Memo<K, V> {
        Memo {
            map: Mutex::default(),
            limit,
        }
    }

    /// Two threads may compute the same value at once: the lock is not held meanwhile.
    pub fn get(&self, key: &K, build: impl FnOnce() -> V) -> V {
        if let Some(v) = self.map.lock().get(key) {
            return v.clone();
        }
        let v = build();
        let mut map = self.map.lock();
        if map.len() >= self.limit {
            map.clear();
        }
        map.insert(key.clone(), v.clone());
        v
    }
}

impl<K: Eq + Hash + Clone, V: Clone> Default for Memo<K, V> {
    fn default() -> Self {
        Memo::new(20_000)
    }
}

/// Little-endian packing of what a memo or a cache file stores.
#[derive(Default)]
pub struct Pack(pub Vec<u8>);

impl Pack {
    pub fn text(&mut self, s: &str) -> &mut Self {
        self.u32(s.len() as u32).0.extend(s.as_bytes());
        self
    }
    pub fn i64(&mut self, v: i64) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    pub fn u32(&mut self, v: u32) -> &mut Self {
        self.0.extend(v.to_le_bytes());
        self
    }
    pub fn f64s(&mut self, v: impl IntoIterator<Item = f64>) -> &mut Self {
        for x in v {
            self.0.extend(x.to_le_bytes());
        }
        self
    }
}

pub struct Unpack<'a>(pub &'a [u8]);

impl Unpack<'_> {
    fn take<const N: usize>(&mut self) -> Option<[u8; N]> {
        let (a, b) = self.0.split_at_checked(N)?;
        self.0 = b;
        a.try_into().ok()
    }
    pub fn u32(&mut self) -> Option<u32> {
        self.take().map(u32::from_le_bytes)
    }
    pub fn i64(&mut self) -> Option<i64> {
        self.take().map(i64::from_le_bytes)
    }
    pub fn f64(&mut self) -> Option<f64> {
        self.take().map(f64::from_le_bytes)
    }
    pub fn text(&mut self) -> Option<String> {
        let n = self.u32()? as usize;
        let (a, b) = self.0.split_at_checked(n)?;
        self.0 = b;
        String::from_utf8(a.to_vec()).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn keys_depend_on_the_cut_between_parts() {
        let m = DiskMemo::new("t", "1");
        assert_ne!(
            m.key().with("ab").with("c").finish(),
            m.key().with("a").with("bc").finish()
        );
        assert_eq!(m.key().with("a").finish().len(), 40);
    }

    #[test]
    fn numbers_come_back() {
        let mut p = Pack::default();
        p.u32(7).f64s([0.1, -2.0]);
        let mut u = Unpack(&p.0);
        assert_eq!(
            (u.u32(), u.f64(), u.f64(), u.f64()),
            (Some(7), Some(0.1), Some(-2.0), None)
        );
    }
}
