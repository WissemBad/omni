//! SQLite catalog of convertible assets, shared by the command line and the interface.
//!
//! One connection, guarded by a lock. A rebuild fills a scratch table and swaps it in one transaction, so readers never
//! see a half-built catalog. `VERSION` is stored in `user_version`: bumping it (new row layout, new path rules)
//! rebuilds the catalog at the next start.

use std::collections::BTreeMap;
use std::path::Path;
use std::sync::Arc;

use anyhow::Result;
use parking_lot::Mutex;
use rusqlite::types::Value as Sql;
use rusqlite::{params_from_iter, Connection, Row};
use serde::Serialize;
use serde_json::{json, Value};

use crate::config;

/// 2: output paths unique per resource (shared readable paths get a hash suffix)
const VERSION: i64 = 2;
const COLUMNS: &str =
    "key TEXT PRIMARY KEY, name TEXT, rel TEXT, size INTEGER, cat TEXT, skinned INTEGER, linked INTEGER";

/// One convertible mesh of a game.
#[derive(Clone, Debug, Serialize)]
pub struct Asset {
    pub key: String,
    pub name: String,
    pub rel: String,
    pub size: i64,
    pub cat: String,
    pub skinned: i64,
    pub linked: i64,
}

impl Asset {
    fn read(r: &Row) -> rusqlite::Result<Asset> {
        Ok(Asset {
            key: r.get("key")?,
            name: r.get("name")?,
            rel: r.get("rel")?,
            size: r.get("size")?,
            cat: r.get("cat")?,
            skinned: r.get("skinned")?,
            linked: r.get("linked")?,
        })
    }
}

/// What a search asks for; the default lists every named asset.
#[derive(Clone, Debug)]
pub struct Filter {
    pub q: String,
    pub cat: String,
    pub skinned: Option<bool>,
    pub named_only: bool,
}

impl Default for Filter {
    fn default() -> Self {
        Filter {
            q: String::new(),
            cat: String::new(),
            skinned: None,
            named_only: true,
        }
    }
}

impl Filter {
    fn sql(&self) -> (String, Vec<Sql>) {
        let mut sql = String::from(" WHERE 1=1");
        let mut args: Vec<Sql> = Vec::new();
        words(&self.q, &mut sql, &mut args);
        under("cat", &self.cat, &mut sql, &mut args);
        if let Some(s) = self.skinned {
            sql += " AND skinned=?";
            args.push((s as i64).into());
        }
        if self.named_only {
            sql += " AND name != ''";
        }
        (sql, args)
    }
}

/// Every word of `q` is in the name, or starts the key.
pub(crate) fn words(q: &str, sql: &mut String, args: &mut Vec<Sql>) {
    for tok in q.to_lowercase().split_whitespace() {
        *sql += " AND (lower(name) LIKE ? OR key LIKE ?)";
        args.push(format!("%{tok}%").into());
        args.push(format!("{}%", tok.to_uppercase()).into());
    }
}

/// `column` is the folder `value` or one below it.
pub(crate) fn under(column: &str, value: &str, sql: &mut String, args: &mut Vec<Sql>) {
    if !value.is_empty() {
        *sql += &format!(" AND ({column} = ? OR {column} LIKE ?)");
        args.push(value.to_string().into());
        args.push(format!("{value}/%").into());
    }
}

/// The catalogs open in this process, one per game.
static OPEN: Mutex<BTreeMap<String, Arc<Catalog>>> = Mutex::new(BTreeMap::new());

/// The catalog of a game, opened once (empty until it is built).
pub fn of(source_id: &str) -> Result<Arc<Catalog>> {
    let mut open = OPEN.lock();
    if let Some(c) = open.get(source_id) {
        return Ok(c.clone());
    }
    let c = Arc::new(Catalog::open(
        &config::get().game_dir(source_id).join("catalog.sqlite"),
    )?);
    open.insert(source_id.into(), c.clone());
    Ok(c)
}

/// Closes the databases (their files are about to be deleted or moved).
pub fn forget() {
    OPEN.lock().clear();
}

pub struct Catalog {
    db: Mutex<Connection>,
    building: Mutex<()>,
}

impl Catalog {
    pub fn open(path: &Path) -> Result<Catalog> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(10))?;
        let v: i64 = db.query_row("PRAGMA user_version", [], |r| r.get(0))?;
        if v != VERSION {
            db.execute_batch("DROP TABLE IF EXISTS assets")?;
        }
        db.execute_batch(&format!(
            "CREATE TABLE IF NOT EXISTS assets({COLUMNS}); CREATE INDEX IF NOT EXISTS assets_cat ON assets(cat)"
        ))?;
        Ok(Catalog {
            db: Mutex::new(db),
            building: Mutex::new(()),
        })
    }

    pub fn count(&self) -> i64 {
        self.db
            .lock()
            .query_row("SELECT COUNT(*) FROM assets", [], |r| r.get(0))
            .unwrap_or(0)
    }

    /// Fill the catalog when it is empty (or when `force`); a build already running is not started twice.
    pub fn build(&self, force: bool, rows: impl FnOnce() -> Result<Vec<Asset>>) -> Result<i64> {
        if self.count() > 0 && !force {
            return Ok(self.count());
        }
        let Some(_one) = self.building.try_lock() else {
            return Ok(self.count());
        };
        let rows = rows()?; // read the game outside the lock of the database
        let mut db = self.db.lock();
        let tx = db.transaction()?;
        tx.execute_batch(&format!(
            "DROP TABLE IF EXISTS assets_new; CREATE TABLE assets_new({COLUMNS})"
        ))?;
        {
            let mut ins = tx.prepare("INSERT OR REPLACE INTO assets_new VALUES(?,?,?,?,?,?,?)")?;
            for r in &rows {
                ins.execute((&r.key, &r.name, &r.rel, r.size, &r.cat, r.skinned, r.linked))?;
            }
        }
        tx.execute_batch(&format!(
            "DROP TABLE assets; ALTER TABLE assets_new RENAME TO assets; \
             CREATE INDEX IF NOT EXISTS assets_cat ON assets(cat); PRAGMA user_version={VERSION}"
        ))?;
        tx.commit()?;
        drop(db);
        Ok(self.count())
    }

    pub fn search(&self, f: &Filter, limit: i64, offset: i64) -> Result<Vec<Asset>> {
        let (w, mut args) = f.sql();
        args.push(limit.into());
        args.push(offset.into());
        let db = self.db.lock();
        let mut q = db.prepare_cached(&format!("SELECT * FROM assets{w} ORDER BY rel LIMIT ? OFFSET ?"))?;
        let rows = q.query_map(params_from_iter(args), Asset::read)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn total(&self, f: &Filter) -> Result<i64> {
        let (w, args) = f.sql();
        Ok(self.db.lock().query_row(
            &format!("SELECT COUNT(*) FROM assets{w}"),
            params_from_iter(args),
            |r| r.get(0),
        )?)
    }

    pub fn keys(&self, f: &Filter, limit: i64) -> Result<Vec<String>> {
        let (w, mut args) = f.sql();
        args.push(limit.into());
        let db = self.db.lock();
        let mut q = db.prepare_cached(&format!("SELECT key FROM assets{w} ORDER BY rel LIMIT ?"))?;
        let rows = q.query_map(params_from_iter(args), |r| r.get(0))?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn get(&self, key: &str) -> Option<Asset> {
        self.db
            .lock()
            .query_row("SELECT * FROM assets WHERE key = ?", [key], Asset::read)
            .ok()
    }

    /// Run a query of a caller that needs its own columns.
    pub fn query<T>(&self, sql: &str, args: Vec<Sql>, f: impl FnMut(&Row) -> rusqlite::Result<T>) -> Result<Vec<T>> {
        let db = self.db.lock();
        let mut q = db.prepare(sql)?;
        let rows = q.query_map(params_from_iter(args), f)?;
        Ok(rows.collect::<rusqlite::Result<_>>()?)
    }

    pub fn categories(&self) -> Result<Vec<Value>> {
        self.query(
            "SELECT cat, COUNT(*) n FROM assets WHERE name != '' GROUP BY cat ORDER BY cat",
            vec![],
            |r| Ok(json!({"cat": r.get::<_, String>(0)?, "n": r.get::<_, i64>(1)?})),
        )
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn asset(key: &str, name: &str, cat: &str, skinned: i64) -> Asset {
        Asset {
            key: key.into(),
            name: name.into(),
            rel: name.to_lowercase(),
            size: 1,
            cat: cat.into(),
            skinned,
            linked: 0,
        }
    }

    #[test]
    fn search_filters_and_rebuild() {
        let d = tempfile::tempdir().unwrap();
        let c = Catalog::open(&d.path().join("c.sqlite")).unwrap();
        let rows = vec![
            asset("01AB", "Big Chair", "props/chairs", 0),
            asset("02CD", "Chair", "props", 1),
            asset("03EF", "", "unnamed", 0),
        ];
        assert_eq!(c.build(false, || Ok(rows)).unwrap(), 3);
        assert_eq!(c.build(false, || unreachable!()).unwrap(), 3);
        let q = |q: &str, cat: &str| Filter {
            q: q.into(),
            cat: cat.into(),
            ..Default::default()
        };
        assert_eq!(c.total(&q("chair", "")).unwrap(), 2);
        assert_eq!(c.keys(&q("big chair", "props"), 10).unwrap(), ["01AB"]);
        assert_eq!(c.keys(&q("02c", ""), 10).unwrap(), ["02CD"]);
        assert_eq!(c.categories().unwrap().len(), 2);
        assert_eq!(c.build(true, || Ok(vec![])).unwrap(), 0);
    }
}
