//! Sounds workbench: the sounds of the game itself (listed once, played one at a time) and the exported folder with its
//! tags.

use std::collections::BTreeMap;
use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;
use std::time::SystemTime;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use parking_lot::Mutex;
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use super::jobs::{Request, Spec};
use super::{bytes, off, send, told, Body, Fail, Reply, Shared, Q, S};
use crate::ir::SoundRef;
use crate::targets::audio::{self, SoundOptions};
use crate::{config, csv, files, logs, settings, windows};

/// One folder per exported format (`auto` is the folder of the sounds itself). omni 1.x also wrote the first two.
const SETS: [&str; 4] = ["ogg", "mp3", "flac", "wav"];

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/{sid}/sounds", get(exported))
        .route("/api/{sid}/sounds/status", get(status))
        .route("/api/{sid}/sounds/export", post(export))
        .route("/api/{sid}/sounds/library", get(library))
        .route("/api/{sid}/sounds/preview", get(preview))
        .route("/api/{sid}/sounds/file", get(file))
        .route("/api/{sid}/sounds/reveal", post(reveal))
        .route("/api/{sid}/sounds/relist", post(relist))
}

/// Events first, then voices, then what only a bank names.
fn rank(folder: &str) -> usize {
    ["events", "voices", "banks"]
        .iter()
        .position(|t| *t == folder)
        .unwrap_or(3)
}

fn top_of(path: &str) -> &str {
    path.split('/').next().unwrap_or(path)
}

/// False for files only known by their hash (`banks/0100.../128d4fdb.flac`).
fn is_named(path: &str) -> bool {
    let name = path.rsplit('/').next().unwrap_or(path);
    let stem = name.rsplit_once('.').map_or(name, |(s, _)| s);
    let hash = (6..=16).contains(&stem.len()) && stem.bytes().all(|b| matches!(b, b'0'..=b'9' | b'a'..=b'f'));
    !hash
}

/// What a list holds: its first folders and its languages, with their number of sounds.
fn facets<'a>(all: impl Iterator<Item = (&'a str, &'a str)>) -> (Value, Value) {
    let (mut tops, mut langs) = (BTreeMap::new(), BTreeMap::new());
    for (path, lang) in all {
        *tops.entry((rank(top_of(path)), top_of(path))).or_insert(0) += 1;
        if !lang.is_empty() {
            *langs.entry(lang).or_insert(0) += 1;
        }
    }
    let list = |v: Vec<(&str, i32)>| {
        v.into_iter()
            .map(|(value, n)| json!({"value": value, "n": n}))
            .collect()
    };
    (
        list(tops.into_iter().map(|((_, t), n)| (t, n)).collect()),
        list(langs.into_iter().collect()),
    )
}

// ---- the exported folder -------------------------------------------------------------------------------------
/// `index.csv` of an exported folder, read again when it changes and searched in memory.
#[derive(Default)]
pub struct Exported {
    list: Mutex<(Option<SystemTime>, Arc<Vec<Line>>)>,
}

struct Line {
    row: csv::Row,
    low: String,
}

impl Line {
    fn get(&self, field: &str) -> &str {
        self.row.get(field).map_or("", String::as_str)
    }
}

impl Exported {
    /// `None` when nothing was exported there.
    fn read(&self, folder: &FsPath) -> anyhow::Result<Option<Arc<Vec<Line>>>> {
        let index = folder.join("index.csv");
        let Some(changed) = files::mtime(&index) else {
            return Ok(None);
        };
        let mut list = self.list.lock();
        if list.0 != Some(changed) {
            let line = |row: csv::Row| {
                let mut l = Line {
                    row,
                    low: String::new(),
                };
                l.low = ["file", "aliases", "title", "album"]
                    .map(|f| l.get(f))
                    .join(" ")
                    .to_lowercase();
                l
            };
            let mut all: Vec<Line> = csv::read(&std::fs::read_to_string(&index)?)
                .into_iter()
                .map(line)
                .collect();
            all.sort_by(|a, b| {
                let key = |l: &Line| (rank(top_of(l.get("file"))), l.get("file").to_string());
                key(a).cmp(&key(b))
            });
            *list = (Some(changed), Arc::new(all));
        }
        Ok(Some(list.1.clone()))
    }
}

/// `<exports>/<source>/sounds/<format>`; without a format, the first set that was exported.
fn folder(sid: &str, set: &str) -> PathBuf {
    let base = config::get().sounds_dir(sid);
    if SETS.contains(&set) {
        return base.join(set);
    }
    let there = SETS
        .iter()
        .map(|f| base.join(f))
        .find(|d| d.join("index.csv").is_file());
    there.unwrap_or(base)
}

/// The sounds of an exported folder, with that folder.
fn index(app: &Shared, sid: &str, set: &str) -> Reply<(PathBuf, Option<Arc<Vec<Line>>>)> {
    let dir = folder(sid, set);
    let read = app.exported.lock().entry(dir.clone()).or_default().clone();
    let lines = read.read(&dir)?;
    Ok((dir, lines))
}

/// What the home page tells of the exported sounds, all formats together.
pub fn overview(sounds: &FsPath) -> Value {
    let read = |set: &str| files::read_json(&sounds.join(set).join("summary.json"));
    let sets: Vec<Value> = SETS.iter().chain(&[""]).filter_map(|s| read(s)).collect();
    let (first, bytes) = (
        sets.first(),
        sets.iter().filter_map(|s| s["bytes"].as_u64()).sum::<u64>(),
    );
    let count = first.map_or(json!(0), |s| s["written"].clone());
    json!({"exported": !sets.is_empty(), "count": count, "bytes": bytes, "summary": first})
}

#[derive(Deserialize)]
struct Set {
    #[serde(default)]
    set: String,
}

async fn status(State(app): S, Path(sid): Path<String>, Q(q): Q<Set>) -> Reply<Json<Value>> {
    told(move || {
        app.need(&sid, "sounds")?;
        let (dir, lines) = index(&app, &sid, &q.set)?;
        let name = files::file_name(&dir);
        let base = config::get().sounds_dir(&sid);
        let sets: Vec<&&str> = SETS
            .iter()
            .filter(|f| base.join(f).join("index.csv").is_file())
            .collect();
        let running = app.jobs.live("sounds", &sid);
        let tagged = lines
            .as_ref()
            .and_then(|l| l.first())
            .is_some_and(|l| l.row.contains_key("title"));
        Ok(json!({
            "exported": lines.is_some(), "path": dir, "count": lines.map_or(0, |l| l.len()),
            "summary": files::read_json(&dir.join("summary.json")), "running": running.first().map(|j| &j["id"]),
            "tagged": tagged, "set": if SETS.contains(&name.as_str()) { name } else { String::new() }, "sets": sets,
        }))
    })
    .await
}

fn hundred() -> usize {
    100
}

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
    #[serde(default)]
    top: String,
    #[serde(default)]
    lang: String,
    #[serde(default)]
    ext: String,
    #[serde(default)]
    set: String,
    #[serde(default)]
    named: i64,
    #[serde(default = "hundred")]
    limit: usize,
    #[serde(default)]
    offset: usize,
}

impl Search {
    /// Whether the text and the first folder of a sound match.
    fn keeps(&self, path: &str, low: &str) -> bool {
        (self.top.is_empty() || path.strip_prefix(&self.top).is_some_and(|p| p.starts_with('/')))
            && self.q.to_lowercase().split_whitespace().all(|w| low.contains(w))
    }
    fn page<T>(&self, hits: Vec<T>) -> impl Iterator<Item = T> {
        hits.into_iter().skip(self.offset).take(self.limit.min(500))
    }
}

async fn exported(State(app): S, Path(sid): Path<String>, Q(s): Q<Search>) -> Reply<Json<Value>> {
    told(move || {
        app.need(&sid, "sounds")?;
        let Some(lines) = index(&app, &sid, &s.set)?.1 else {
            return Ok(json!({"total": 0, "items": [], "tops": [], "langs": []}));
        };
        let (below, end) = (format!("/{}/", s.lang), format!(".{}", s.ext));
        let keep = |l: &&Line| {
            let (file, lang) = (l.get("file"), l.get("language"));
            s.keeps(file, &l.low)
                && (s.named == 0 || is_named(file))
                && (s.lang.is_empty() || lang == s.lang || (lang.is_empty() && file.contains(&below)))
                && (s.ext.is_empty() || file.ends_with(&end))
        };
        let hits: Vec<&Line> = lines.iter().filter(keep).collect();
        let item = |l: &Line| {
            let aliases: Vec<&str> = l.get("aliases").split('|').map(str::trim).filter(|a| !a.is_empty()).collect();
            json!({
                "file": l.get("file"), "seconds": l.get("seconds"), "channels": l.get("channels"), "rate": l.get("rate"),
                "codec": l.get("codec"), "named": is_named(l.get("file")), "title": l.get("title"),
                "album": l.get("album"), "genre": l.get("genre"), "language": l.get("language"),
                "sources": l.get("sources").split_whitespace().take(4).collect::<Vec<_>>(),
                "aliases": aliases.iter().take(6).collect::<Vec<_>>(), "alias_count": aliases.len(),
            })
        };
        let (tops, langs) = facets(lines.iter().map(|l| (l.get("file"), l.get("language"))));
        let total = hits.len();
        Ok(json!({"total": total, "tops": tops, "langs": langs, "items": s.page(hits).map(item).collect::<Vec<_>>()}))
    })
    .await
}

/// A path inside an exported folder.
fn inside(sid: &str, set: &str, path: &str) -> Reply<PathBuf> {
    files::within(&folder(sid, set), path)
        .filter(|f| f.exists())
        .ok_or_else(|| Fail::missing("Introuvable"))
}

#[derive(Deserialize)]
struct One {
    #[serde(default)]
    path: String,
    #[serde(default)]
    set: String,
}

async fn file(State(app): S, Path(sid): Path<String>, Q(q): Q<One>, headers: HeaderMap) -> Reply<Response> {
    let f = off(move || {
        app.need(&sid, "sounds")?;
        inside(&sid, &q.set, &q.path).and_then(|f| {
            if f.is_file() {
                Ok(f)
            } else {
                Err(Fail::missing("Introuvable"))
            }
        })
    })
    .await?;
    let mime = match files::ext(&f).as_str() {
        ".ogg" => "audio/ogg",
        ".flac" => "audio/flac",
        ".wav" => "audio/wav",
        ".mp3" => "audio/mpeg",
        _ => "application/octet-stream",
    };
    send(headers, f, mime).await
}

async fn reveal(State(app): S, Path(sid): Path<String>, Q(q): Q<One>) -> Reply<Json<Value>> {
    told(move || {
        app.need(&sid, "sounds")?;
        let f = if q.path.is_empty() {
            folder(&sid, &q.set)
        } else {
            inside(&sid, &q.set, &q.path)?
        };
        windows::reveal(&f)?;
        Ok(json!({"ok": true}))
    })
    .await
}

// ---- export --------------------------------------------------------------------------------------------------
#[derive(Clone, Default, Deserialize, Serialize)]
#[serde(default)]
pub struct Export {
    format: Option<String>,
    #[serde(rename = "match")]
    matching: String,
    languages: Option<String>,
    /// One of the folders of the sounds (default: the one of the format).
    folder: String,
    /// Rewrite files already exported (new names, new tags).
    force: bool,
    /// Then remove the files an earlier naming left.
    clean: bool,
    workers: Option<usize>,
}

/// Queue the export; an interrupted one resumes where it stopped (existing files are kept).
pub fn start(app: &Shared, sid: &str, req: Export) -> Reply {
    let source = app.need(sid, "sounds")?;
    let st = settings::load()["sounds"].take();
    let text = |given: &Option<String>, key: &str| match given {
        Some(v) if !v.is_empty() => v.clone(),
        _ => st[key].as_str().unwrap_or_default().to_string(),
    };
    let format = match text(&req.format, "format") {
        f if audio::FORMATS.contains(&f.as_str()) => f,
        _ => "auto".into(), // a job of omni 1.x run again
    };
    let workers = req
        .workers
        .filter(|w| *w > 0)
        .unwrap_or_else(|| st["workers"].as_u64().unwrap_or(0) as usize);
    let opts = SoundOptions {
        workers: if workers == 0 { settings::cpus() } else { workers },
        matching: req.matching.clone(),
        tags: st["tags"] == true,
        skip_stubs: st["skip_stubs"] == true,
        languages: text(&req.languages, "languages"),
        force: req.force,
        clean: req.clean,
        format: format.clone(),
        ..Default::default()
    };
    // `auto` written after another format stays in the folder of the sounds itself
    let set = if req.folder.is_empty() { &format } else { &req.folder };
    let base = config::get().sounds_dir(sid);
    let out = if SETS.contains(&set.as_str()) {
        base.join(set)
    } else {
        base
    };
    let new = Spec::new("sounds", format!("Sons ({format})"), sid).request(Request::new("sounds", sid, &req));
    let id = app.jobs.start(new, move |h| {
        h.steps(3);
        h.step("Liste des sons", 0);
        let refs = source.list_sounds(&|m| h.say(m), false)?;
        h.task(|t| audio::export(&*source, refs, &out, &opts, t))
    })?;
    Ok(json!({"job": id}))
}

async fn export(State(app): S, Path(sid): Path<String>, Body(b): Body<Export>) -> Reply<Json<Value>> {
    told(move || start(&app, &sid, b)).await
}

/// List the sounds of the game again (names, banks): after an update of the game or of omni.
async fn relist(State(app): S, Path(sid): Path<String>) -> Reply<Json<Value>> {
    told(move || {
        let source = app.need(&sid, "sounds")?;
        let me = app.clone();
        let id = app
            .jobs
            .start(Spec::new("maintenance", "Liste des sons", &sid).locked(), move |h| {
                let refs = source.list_sounds(&|m| h.say(m), true)?;
                me.libraries.lock().remove(source.id());
                Ok(json!({"references": refs.len()}))
            })?;
        Ok(json!({"job": id}))
    })
    .await
}

// ---- the sounds of the game ----------------------------------------------------------------------------------
/// The game's own list, read once in the background: the explorer works before anything is exported.
#[derive(Default)]
pub struct Library {
    state: Mutex<Listing>,
}

#[derive(Clone, Default)]
enum Listing {
    #[default]
    Idle,
    Building,
    Ready(Arc<Vec<(SoundRef, String)>>),
    Failed(String),
}

fn meta<'a>(r: &'a SoundRef, key: &str) -> &'a str {
    r.meta.get(key).map_or("", String::as_str)
}

/// The language of a sound: its tag, else the folder of a voice.
fn language(r: &SoundRef) -> &str {
    let parts: Vec<&str> = r.path.split('/').collect();
    match meta(r, "language") {
        "" if parts[0] == "voices" && parts.len() > 2 => parts[1],
        l => l,
    }
}

fn listing(app: &Shared, sid: &str) -> Reply<Listing> {
    let source = app.need(sid, "sounds")?;
    let lib = app.libraries.lock().entry(sid.into()).or_default().clone();
    let mut state = lib.state.lock();
    if matches!(*state, Listing::Idle | Listing::Failed(_)) {
        let shown = std::mem::replace(&mut *state, Listing::Building);
        let lib = lib.clone();
        std::thread::spawn(move || {
            let read = logs::guarded("liste des sons", || {
                let mut refs = source.list_sounds(&|_| {}, false)?;
                refs.sort_by_cached_key(|r| (r.path.to_lowercase(), r.priority));
                let low = |r: SoundRef| {
                    let text = [&r.path, meta(&r, "title"), meta(&r, "album"), meta(&r, "artist")]
                        .join(" ")
                        .to_lowercase();
                    (r, text)
                };
                Ok(refs.into_iter().map(low).collect())
            });
            *lib.state.lock() = match read {
                Ok(refs) => Listing::Ready(Arc::new(refs)),
                Err(e) => Listing::Failed(format!("{e:#}")),
            };
        });
        // a failure is told once, then the next request tries again
        return Ok(if let Listing::Failed(_) = shown {
            shown
        } else {
            Listing::Building
        });
    }
    Ok(state.clone())
}

async fn library(State(app): S, Path(sid): Path<String>, Q(s): Q<Search>) -> Reply<Json<Value>> {
    told(move || {
        let empty = |state: &str, error: String| {
            Ok(json!({"state": state, "error": error, "total": 0, "items": [], "tops": [], "langs": []}))
        };
        let refs = match listing(&app, &sid)? {
            Listing::Ready(refs) => refs,
            Listing::Failed(why) => return empty("error", why),
            _ => return empty("building", String::new()),
        };
        let keep = |(_, (r, low)): &(usize, &(SoundRef, String))| {
            s.keeps(&r.path, low) && (s.lang.is_empty() || language(r) == s.lang)
        };
        let hits: Vec<(usize, &(SoundRef, String))> = refs.iter().enumerate().filter(keep).collect();
        let item = |(i, (r, _)): (usize, &(SoundRef, String))| {
            json!({"id": i, "file": r.path, "seconds": "", "channels": "", "rate": "", "codec": "", "named": is_named(&r.path),
                   "title": meta(r, "title"), "album": meta(r, "album"), "genre": meta(r, "genre"), "language": language(r),
                   "sources": [], "aliases": [], "alias_count": 0})
        };
        let (tops, langs) = facets(refs.iter().map(|(r, _)| (r.path.as_str(), language(r))));
        let total = hits.len();
        let items: Vec<Value> = s.page(hits).map(item).collect();
        Ok(json!({"state": "ready", "error": "", "total": total, "tops": tops, "langs": langs, "items": items}))
    })
    .await
}

#[derive(Deserialize)]
struct Id {
    id: usize,
}

async fn preview(State(app): S, Path(sid): Path<String>, Q(q): Q<Id>) -> Reply<Response> {
    let (data, mime) = off(move || {
        let source = app.need(&sid, "sounds")?;
        let Listing::Ready(refs) = listing(&app, &sid)? else {
            return Err(Fail::missing("Introuvable"));
        };
        let (r, _) = refs.get(q.id).ok_or_else(|| Fail::missing("Introuvable"))?;
        audio::playable(&*source, r).map_err(|e| Fail::unreadable(format!("Lecture impossible : {e:#}")))
    })
    .await?;
    let mut answer = bytes(data, mime);
    answer
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("max-age=3600"));
    Ok(answer)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn hashes_are_not_names() {
        assert!(!is_named("banks/01/128d4fdb.flac"));
        assert!(is_named("events/door_open.ogg"));
        assert!(is_named("events/cafe.ogg"));
    }

    #[test]
    fn folders_come_in_order() {
        let all = [
            ("banks/a.ogg", ""),
            ("voices/fr/b.ogg", "fr"),
            ("zz/c.ogg", ""),
            ("events/d.ogg", ""),
            ("events/e.ogg", ""),
        ];
        let (tops, langs) = facets(all.into_iter());
        let names: Vec<&str> = tops
            .as_array()
            .unwrap()
            .iter()
            .map(|t| t["value"].as_str().unwrap())
            .collect();
        assert_eq!(names, ["events", "voices", "banks", "zz"]);
        assert_eq!(tops[0]["n"], 2);
        assert_eq!(langs, json!([{"value": "fr", "n": 1}]));
    }

    #[test]
    fn an_index_is_read_again_when_it_changes() {
        let d = tempfile::tempdir().unwrap();
        let e = Exported::default();
        assert!(e.read(d.path()).unwrap().is_none());
        std::fs::write(
            d.path().join("index.csv"),
            "file,title\nbanks/a.ogg,X\nevents/b.ogg,Porte\n",
        )
        .unwrap();
        let lines = e.read(d.path()).unwrap().unwrap();
        assert_eq!(lines[0].get("file"), "events/b.ogg");
        assert!(lines[0].low.contains("porte"));
    }
}
