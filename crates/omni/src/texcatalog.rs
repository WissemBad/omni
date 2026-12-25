//! SQLite catalog of a source's textures and of the links texture -> material -> model (the Textures workbench).
//!
//! Built once from [`crate::sources::Source::texture_index`] and rebuilt on demand. Any source offering the `textures`
//! capability gets search, folders, filters and the "used by" lists for free.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::Arc;
use std::time::Instant;

use anyhow::Result;
use parking_lot::Mutex;
use rusqlite::types::{Value as Sql, ValueRef};
use rusqlite::{params_from_iter, Connection, OptionalExtension};
use serde_json::{json, Map, Value};

use crate::catalog::{under, words};
use crate::config;

const VERSION: i64 = 4;

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS meta(k TEXT PRIMARY KEY, v TEXT);
CREATE TABLE IF NOT EXISTS textures(key TEXT PRIMARY KEY, name TEXT, folder TEXT, fmt TEXT,
    width INTEGER, height INTEGER, mips INTEGER, bytes INTEGER, role TEXT, named INTEGER,
    materials INTEGER DEFAULT 0, models INTEGER DEFAULT 0);
CREATE TABLE IF NOT EXISTS materials(key TEXT PRIMARY KEY, name TEXT, cls TEXT, source TEXT);
CREATE TABLE IF NOT EXISTS tex_mat(tex TEXT, mat TEXT, slot TEXT, role TEXT);
CREATE TABLE IF NOT EXISTS mat_model(mat TEXT, model TEXT);
CREATE INDEX IF NOT EXISTS tex_folder ON textures(folder);
CREATE INDEX IF NOT EXISTS tm_tex ON tex_mat(tex);
CREATE INDEX IF NOT EXISTS tm_mat ON tex_mat(mat);
CREATE INDEX IF NOT EXISTS mm_mat ON mat_model(mat);
CREATE INDEX IF NOT EXISTS mm_model ON mat_model(model);";

#[derive(Clone, Debug, Default)]
pub struct TextureRow {
    pub key: String,
    pub name: String,
    pub folder: String,
    pub fmt: String,
    pub width: u32,
    pub height: u32,
    pub mips: u32,
    pub bytes: u64,
    pub role: String,
    pub named: bool,
}

#[derive(Clone, Debug, Default)]
pub struct MaterialRow {
    pub key: String,
    pub name: String,
    pub cls: String,
    pub source: String,
}

/// Everything the texture browser needs, as a source lists it.
#[derive(Clone, Debug, Default)]
pub struct TextureIndex {
    pub textures: Vec<TextureRow>,
    pub materials: Vec<MaterialRow>,
    /// (texture, material, slot, role)
    pub tex_mat: Vec<(String, String, String, String)>,
    /// (material, model)
    pub mat_model: Vec<(String, String)>,
}

/// What a texture search asks for; empty fields do not filter.
#[derive(Clone, Debug, Default)]
pub struct Filter {
    pub q: String,
    pub folder: String,
    pub fmt: String,
    pub role: String,
    /// used | unused | named
    pub usage: String,
    pub min_size: i64,
}

impl Filter {
    fn sql(&self) -> (String, Vec<Sql>) {
        let (mut sql, mut args) = (String::from(" WHERE 1=1"), Vec::new());
        words(&self.q, &mut sql, &mut args);
        under("folder", &self.folder, &mut sql, &mut args);
        for (col, v) in [("fmt", &self.fmt), ("role", &self.role)] {
            if !v.is_empty() {
                sql += &format!(" AND {col} = ?");
                args.push(v.clone().into());
            }
        }
        sql += match self.usage.as_str() {
            "used" => " AND materials > 0",
            "unused" => " AND materials = 0",
            "named" => " AND named = 1",
            _ => "",
        };
        if self.min_size > 0 {
            sql += " AND max(width, height) >= ?";
            args.push(self.min_size.into());
        }
        (sql, args)
    }
}

#[derive(Default, Clone)]
struct Progress {
    text: String,
    error: String,
}

/// The catalogs open in this process, one per game.
static OPEN: Mutex<BTreeMap<String, Arc<TextureCatalog>>> = Mutex::new(BTreeMap::new());

/// The texture catalog of a game, opened once (empty until it is built).
pub fn of(source_id: &str) -> Result<Arc<TextureCatalog>> {
    let mut open = OPEN.lock();
    if let Some(c) = open.get(source_id) {
        return Ok(c.clone());
    }
    let c = Arc::new(TextureCatalog::open(
        &config::get().game_dir(source_id).join("textures.sqlite"),
    )?);
    open.insert(source_id.into(), c.clone());
    Ok(c)
}

/// Closes the databases (their files are about to be deleted or moved).
pub fn forget() {
    OPEN.lock().clear();
}

pub struct TextureCatalog {
    db: Mutex<Connection>,
    building: AtomicBool,
    progress: Mutex<Progress>,
}

/// A row as a JSON object, column names as keys.
fn object(r: &rusqlite::Row) -> rusqlite::Result<Map<String, Value>> {
    let names = r.as_ref().column_names();
    let mut out = Map::new();
    for (i, n) in names.enumerate() {
        let v = match r.get_ref(i)? {
            ValueRef::Null | ValueRef::Blob(_) => Value::Null,
            ValueRef::Integer(x) => x.into(),
            ValueRef::Real(x) => x.into(),
            ValueRef::Text(t) => String::from_utf8_lossy(t).into_owned().into(),
        };
        out.insert(n.to_string(), v);
    }
    Ok(out)
}

fn rows(db: &Connection, sql: &str, args: Vec<Sql>) -> Result<Vec<Value>> {
    let mut q = db.prepare_cached(sql)?;
    let r = q.query_map(params_from_iter(args), |r| object(r).map(Value::Object))?;
    Ok(r.collect::<rusqlite::Result<_>>()?)
}

impl TextureCatalog {
    pub fn open(path: &Path) -> Result<TextureCatalog> {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d)?;
        }
        let db = Connection::open(path)?;
        db.busy_timeout(std::time::Duration::from_secs(10))?;
        db.execute_batch(SCHEMA)?;
        Ok(TextureCatalog {
            db: Mutex::new(db),
            building: AtomicBool::new(false),
            progress: Mutex::default(),
        })
    }

    // ---- build -------------------------------------------------------------------------------------------
    pub fn ready(&self) -> bool {
        let db = self.db.lock();
        let v: Option<String> = db
            .query_row("SELECT v FROM meta WHERE k='version'", [], |r| r.get(0))
            .optional()
            .ok()
            .flatten();
        v.and_then(|v| v.parse::<i64>().ok()) == Some(VERSION) && count(&db) > 0
    }

    pub fn count(&self) -> i64 {
        count(&self.db.lock())
    }
    pub fn building(&self) -> bool {
        self.building.load(Ordering::SeqCst)
    }
    pub fn progress(&self) -> String {
        self.progress.lock().text.clone()
    }
    pub fn error(&self) -> String {
        self.progress.lock().error.clone()
    }

    /// Read the game and write the catalog; two callers never build at the same time. Errors are kept for
    /// [`error`](Self::error).
    pub fn build(&self, index: impl FnOnce(crate::progress::Say) -> Result<TextureIndex>) {
        if self.building.swap(true, Ordering::SeqCst) {
            return;
        }
        *self.progress.lock() = Progress::default();
        let t0 = Instant::now();
        let say = |m: &str| self.progress.lock().text = m.to_string();
        let r = crate::logs::guarded("catalogue des textures", || {
            let idx = index(&say)?;
            say("écriture du catalogue");
            self.store(&idx)?;
            Ok(idx.textures.len())
        });
        match r {
            Ok(n) => say(&format!("{n} textures indexées en {:.0} s", t0.elapsed().as_secs_f64())),
            Err(e) => {
                log::warn!("texture catalog: {e:#}");
                self.progress.lock().error = format!("{e:#}");
            }
        }
        self.building.store(false, Ordering::SeqCst);
    }

    fn store(&self, idx: &TextureIndex) -> Result<()> {
        let mut users: HashMap<&str, BTreeSet<&str>> = HashMap::new();
        for (tex, mat, _, _) in &idx.tex_mat {
            users.entry(tex).or_default().insert(mat);
        }
        let mut models: HashMap<&str, HashSet<&str>> = HashMap::new();
        for (mat, model) in &idx.mat_model {
            models.entry(mat).or_default().insert(model);
        }
        let mut db = self.db.lock();
        let tx = db.transaction()?;
        tx.execute_batch("DELETE FROM textures; DELETE FROM materials; DELETE FROM tex_mat; DELETE FROM mat_model")?;
        {
            let mut q = tx.prepare("INSERT OR REPLACE INTO textures VALUES(?,?,?,?,?,?,?,?,?,?,?,?)")?;
            for r in &idx.textures {
                let mats = users.get(r.key.as_str());
                let used: HashSet<&str> = mats
                    .into_iter()
                    .flatten()
                    .filter_map(|m| models.get(m))
                    .flatten()
                    .copied()
                    .collect();
                q.execute((
                    &r.key,
                    &r.name,
                    &r.folder,
                    &r.fmt,
                    r.width,
                    r.height,
                    r.mips,
                    r.bytes as i64,
                    &r.role,
                    r.named,
                    mats.map_or(0, |m| m.len()) as i64,
                    used.len() as i64,
                ))?;
            }
            let mut q = tx.prepare("INSERT OR REPLACE INTO materials VALUES(?,?,?,?)")?;
            for m in &idx.materials {
                q.execute((&m.key, &m.name, &m.cls, &m.source))?;
            }
            let mut q = tx.prepare("INSERT INTO tex_mat VALUES(?,?,?,?)")?;
            for t in &idx.tex_mat {
                q.execute((&t.0, &t.1, &t.2, &t.3))?;
            }
            let mut q = tx.prepare("INSERT INTO mat_model VALUES(?,?)")?;
            for t in &idx.mat_model {
                q.execute((&t.0, &t.1))?;
            }
            let mut q = tx.prepare("INSERT OR REPLACE INTO meta VALUES(?, ?)")?;
            q.execute(("version", VERSION.to_string()))?;
            q.execute(("built", crate::files::now().to_string()))?;
        }
        tx.commit()?;
        Ok(())
    }

    // ---- queries -----------------------------------------------------------------------------------------
    pub fn search(&self, f: &Filter, sort: &str, limit: i64, offset: i64) -> Result<(i64, Vec<Value>)> {
        let (w, mut args) = f.sql();
        let order = match sort {
            "size" => "bytes DESC",
            "dims" => "width * height DESC",
            "used" => "models DESC",
            _ => "folder, name",
        };
        let db = self.db.lock();
        let total = db.query_row(
            &format!("SELECT COUNT(*) FROM textures{w}"),
            params_from_iter(args.iter()),
            |r| r.get(0),
        )?;
        args.push(limit.into());
        args.push(offset.into());
        let sql = format!("SELECT * FROM textures{w} ORDER BY {order} LIMIT ? OFFSET ?");
        Ok((total, rows(&db, &sql, args)?))
    }

    /// Formats and roles of the textures a filter keeps, with their number.
    pub fn facets(&self, q: &str, folder: &str, usage: &str) -> Result<Value> {
        let (w, args) = Filter {
            q: q.into(),
            folder: folder.into(),
            usage: usage.into(),
            ..Default::default()
        }
        .sql();
        let db = self.db.lock();
        let by = |col: &str| {
            let sql = format!("SELECT {col} AS value, COUNT(*) AS n FROM textures{w} GROUP BY {col} ORDER BY n DESC");
            rows(&db, &sql, args.clone())
        };
        Ok(json!({"fmt": by("fmt")?, "role": by("role")?}))
    }

    pub fn categories(&self) -> Result<Vec<Value>> {
        rows(
            &self.db.lock(),
            "SELECT folder AS cat, COUNT(*) AS n FROM textures GROUP BY folder ORDER BY folder",
            vec![],
        )
    }

    pub fn get(&self, key: &str) -> Result<Option<Value>> {
        let sql = "SELECT * FROM textures WHERE key = ?";
        Ok(rows(&self.db.lock(), sql, vec![key.to_uppercase().into()])?.pop())
    }

    /// Materials using a texture (with the slot) and the models using those materials.
    pub fn users(&self, key: &str, limit: i64) -> Result<(Vec<Value>, Vec<String>)> {
        let key = key.to_uppercase();
        let db = self.db.lock();
        let mats = rows(
            &db,
            "SELECT m.key, m.name, m.cls, m.source, t.slot, t.role FROM tex_mat t JOIN materials m ON m.key = t.mat \
             WHERE t.tex = ? ORDER BY m.name LIMIT ?",
            vec![key.clone().into(), limit.into()],
        )?;
        let mut q = db.prepare_cached(
            "SELECT DISTINCT mm.model FROM tex_mat t JOIN mat_model mm ON mm.mat = t.mat WHERE t.tex = ? LIMIT ?",
        )?;
        let models = q
            .query_map((key, limit), |r| r.get(0))?
            .collect::<rusqlite::Result<_>>()?;
        Ok((mats, models))
    }

    /// Every texture a model's materials use (the reverse link, for the model inspectors).
    pub fn textures_of_model(&self, model: &str) -> Result<Vec<Value>> {
        rows(
            &self.db.lock(),
            "SELECT DISTINCT tx.*, t.slot, t.role AS slot_role, t.mat FROM mat_model mm \
             JOIN tex_mat t ON t.mat = mm.mat JOIN textures tx ON tx.key = t.tex WHERE mm.model = ?",
            vec![model.to_uppercase().into()],
        )
    }

    pub fn stats(&self) -> Result<Value> {
        let db = self.db.lock();
        let n: BTreeMap<&str, i64> = db.query_row(
            "SELECT COUNT(*), SUM(bytes), SUM(named), SUM(materials > 0) FROM textures",
            [],
            |r| {
                let g = |i| Ok::<_, rusqlite::Error>(r.get::<_, Option<i64>>(i)?.unwrap_or(0));
                Ok([("textures", g(0)?), ("bytes", g(1)?), ("named", g(2)?), ("used", g(3)?)].into())
            },
        )?;
        Ok(json!({"textures": n["textures"], "bytes": n["bytes"], "named": n["named"], "used": n["used"]}))
    }

    pub fn material_textures(&self, key: &str) -> Result<Vec<Value>> {
        rows(
            &self.db.lock(),
            "SELECT tx.key, tx.name, tx.fmt, tx.width, tx.height, tx.role, t.slot FROM tex_mat t \
             JOIN textures tx ON tx.key = t.tex WHERE t.mat = ?",
            vec![key.to_uppercase().into()],
        )
    }

    /// The game material a converted VMT comes from: omni names it `<slug>_<6 hex of the material key>`, optionally
    /// followed by a variant tag (`_<6 hex>`).
    pub fn material_for_vmt(&self, vmt_name: &str) -> Result<Option<Value>> {
        let low = vmt_name.to_lowercase();
        let parts: Vec<&str> = low.split('_').collect();
        let hex6 = |s: &str| s.len() == 6 && s.bytes().all(|c| c.is_ascii_digit() || (b'a'..=b'f').contains(&c));
        for i in [parts.len().wrapping_sub(1), parts.len().wrapping_sub(2)] {
            if i == 0 || i >= parts.len() || !hex6(parts[i]) {
                continue;
            }
            let args = vec![
                format!("%{}", parts[i].to_uppercase()).into(),
                parts[..=i].join("_").into(),
            ];
            let hit = rows(
                &self.db.lock(),
                "SELECT * FROM materials WHERE key LIKE ? AND lower(name) = ?",
                args,
            )?;
            if let Some(Value::Object(mut m)) = hit.into_iter().next() {
                let key = m["key"].as_str().unwrap_or_default().to_string();
                m.insert("textures".into(), self.material_textures(&key)?.into());
                return Ok(Some(Value::Object(m)));
            }
        }
        Ok(None)
    }
}

fn count(db: &Connection) -> i64 {
    db.query_row("SELECT COUNT(*) FROM textures", [], |r| r.get(0))
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn links_and_vmt_names() {
        let d = tempfile::tempdir().unwrap();
        let c = TextureCatalog::open(&d.path().join("t.sqlite")).unwrap();
        assert!(!c.ready());
        c.build(|_| {
            Ok(TextureIndex {
                textures: vec![TextureRow {
                    key: "AA".into(),
                    name: "crate/diffuse".into(),
                    folder: "props/x".into(),
                    fmt: "BC1".into(),
                    width: 8,
                    height: 4,
                    named: true,
                    role: "base".into(),
                    ..Default::default()
                }],
                materials: vec![MaterialRow {
                    key: "00000000000ABCDE".into(),
                    name: "crate_0abcde".into(),
                    ..Default::default()
                }],
                tex_mat: vec![("AA".into(), "00000000000ABCDE".into(), "s".into(), "base".into())],
                mat_model: vec![("00000000000ABCDE".into(), "M1".into())],
            })
        });
        assert!(c.ready() && c.error().is_empty(), "{}", c.error());
        let (n, r) = c
            .search(
                &Filter {
                    q: "DIFF".into(),
                    folder: "props".into(),
                    min_size: 8,
                    ..Default::default()
                },
                "size",
                10,
                0,
            )
            .unwrap();
        assert_eq!((n, r[0]["models"].as_i64()), (1, Some(1)));
        let m = c.material_for_vmt("crate_0abcde_123456").unwrap().unwrap();
        assert_eq!(m["textures"][0]["key"], "AA");
        assert_eq!(c.users("aa", 10).unwrap().1, ["M1"]);
        assert!(c.material_for_vmt("abcdef").unwrap().is_none());
    }
}
