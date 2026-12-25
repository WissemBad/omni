//! Long operations started from the interface (conversions, playermodels, sound export, indexing, setup steps).
//!
//! * One heavy job at a time. Conversions, exports, indexing and setup steps share the CPU, the disk and the sandbox:
//!   they wait in a queue (a job can be moved to the front). Quick, user-driven jobs (one playermodel) run at once. An
//!   identical job already queued or running is refused.
//! * Persistent. Jobs, the end of their log and every result live in `<workspace>/state/jobs.sqlite`: the history
//!   survives a restart, a job that was cut short is marked *interrupted* and can be resumed.
//! * Observable. A counter changes at every state change, so the interface is told instead of asking. Results are read by
//!   pages, failures are grouped by cause.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::Path;
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, LazyLock, OnceLock, Weak};
use std::time::Duration;

use anyhow::Result;
use indexmap::IndexMap;
use omni_formats::eta::{Eta, Rate};
use parking_lot::Mutex;
use regex::Regex;
use rusqlite::{params, params_from_iter, Connection};
use serde::Serialize;
use serde_json::{json, Value};
use tokio::sync::watch;

use super::Fail;
use crate::files::now;
use crate::logs;
use crate::progress::{is_cancelled, Cancel, Task};

const HEAVY: [&str; 5] = ["props", "sounds", "setup", "textures", "maintenance"];
/// Jobs kept in the history.
const KEEP: usize = 200;
const LOG_LINES: usize = 400;
/// Results of a job kept in memory (the database has them all).
const RECENT: usize = 300;
const CUT_SHORT: &str = "omni a été fermé pendant ce travail : « Reprendre » relance ce qui reste";

const SCHEMA: &str = "
CREATE TABLE IF NOT EXISTS jobs(
    id TEXT PRIMARY KEY, kind TEXT, label TEXT, source TEXT, phase TEXT, done INTEGER, total INTEGER, error TEXT,
    summary TEXT, started REAL, ended REAL, cancellable INTEGER, request TEXT, counts TEXT, log TEXT, models INTEGER,
    last_model TEXT, heavy INTEGER);
CREATE TABLE IF NOT EXISTS results(
    job TEXT, seq INTEGER, status TEXT, key TEXT, data TEXT, PRIMARY KEY(job, seq)) WITHOUT ROWID;
CREATE INDEX IF NOT EXISTS results_status ON results(job, status);";

/// What the first error of a failed result is grouped under in the report. The last ones are messages of omni 1.x.
const CAUSES: [(&str, &str); 12] = [
    ("timed out", "studiomdl : délai dépassé (maillage trop lourd)"),
    ("ACCESS_VIOLATION|crashed with code", "studiomdl : plantage"),
    ("produced no files", "studiomdl : aucun fichier produit"),
    ("Aborted Processing|vertex sort", "studiomdl : maillage refusé"),
    (
        r"os error (5|13|32)\b|PermissionError|WinError 32",
        "Fichier verrouillé (GMod ouvert ?)",
    ),
    (r"os error [23]\b|FileNotFoundError|No such file", "Fichier introuvable"),
    ("no geometry", "Aucune géométrie"),
    ("only decal", "Calques décalcomanie seulement"),
    (
        "erreur interne|NativeError|panicked",
        "Erreur interne (fichier corrompu ?)",
    ),
    (r"os error (12|1455)\b|MemoryError", "Mémoire insuffisante"),
    (r"os error (28|112)\b", "Disque plein"),
    ("process crashed", "Plantage du processus de conversion"),
];

/// Short, stable name of why a result failed: its first error, without ids nor numbers.
pub fn cause_of(result: &Value) -> String {
    static KNOWN: LazyLock<Vec<(Regex, &str)>> =
        LazyLock::new(|| CAUSES.iter().map(|(p, c)| (Regex::new(p).unwrap(), *c)).collect());
    static NUMBERS: LazyLock<Regex> = LazyLock::new(|| Regex::new("0x[0-9a-fA-F]+|[0-9A-F]{8,}|[0-9]+").unwrap());
    let text = first_error(result);
    if let Some((_, cause)) = KNOWN.iter().find(|(p, _)| p.is_match(text)) {
        return cause.to_string();
    }
    let short: String = NUMBERS.replace_all(text, "#").chars().take(90).collect();
    match short.trim() {
        "" => "Cause inconnue".into(),
        s => s.into(),
    }
}

fn first_error(result: &Value) -> &str {
    let e = &result["errors"];
    e.as_str().or(e[0].as_str()).unwrap_or_default()
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum Phase {
    Queued,
    Running,
    Done,
    Error,
    Cancelled,
    Interrupted,
}

impl Phase {
    const ALL: [(Phase, &str); 6] = [
        (Phase::Queued, "queued"),
        (Phase::Running, "running"),
        (Phase::Done, "done"),
        (Phase::Error, "error"),
        (Phase::Cancelled, "cancelled"),
        (Phase::Interrupted, "interrupted"),
    ];
    fn name(self) -> &'static str {
        Phase::ALL.iter().find(|p| p.0 == self).map_or("", |p| p.1)
    }
    fn live(self) -> bool {
        matches!(self, Phase::Queued | Phase::Running)
    }
}

/// A named step of a job, with its own counter when it has a total.
#[derive(Clone, Debug, Serialize)]
struct Stage {
    label: String,
    index: u32,
    of: u32,
    done: u64,
    total: u64,
}

/// What to run again: the operation, the game, the request, and which field of it lists the items.
#[derive(Clone, Debug, Serialize)]
pub struct Request {
    pub op: String,
    pub sid: String,
    pub body: Value,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub field: Option<String>,
}

impl Request {
    pub fn new(op: &str, sid: &str, body: impl Serialize) -> Request {
        Request {
            op: op.into(),
            sid: sid.into(),
            body: serde_json::to_value(body).unwrap_or_default(),
            field: None,
        }
    }
    pub fn listing(mut self, field: &str) -> Request {
        self.field = Some(field.into());
        self
    }
    fn read(v: &Value) -> Option<Request> {
        let text = |k: &str| Some(v[k].as_str()?.to_string());
        Some(Request {
            op: text("op")?,
            sid: text("sid")?,
            body: v["body"].clone(),
            field: text("field"),
        })
    }
}

/// A job to create.
#[derive(Default)]
pub struct Spec {
    pub kind: &'static str,
    pub label: String,
    pub source: String,
    pub total: u64,
    /// Cannot be stopped once it runs.
    pub locked: bool,
    pub request: Option<Request>,
    /// Two live heavy jobs never have the same one.
    pub dedupe: Option<String>,
}

impl Spec {
    pub fn new(kind: &'static str, label: impl Into<String>, source: &str) -> Spec {
        Spec {
            kind,
            label: label.into(),
            source: source.into(),
            ..Default::default()
        }
    }
    pub fn total(self, total: usize) -> Spec {
        Spec {
            total: total as u64,
            ..self
        }
    }
    pub fn locked(self) -> Spec {
        Spec { locked: true, ..self }
    }
    pub fn request(self, r: Request) -> Spec {
        Spec {
            request: Some(r),
            ..self
        }
    }
    pub fn dedupe(self, d: impl Into<String>) -> Spec {
        Spec {
            dedupe: Some(d.into()),
            ..self
        }
    }
}

type Work = Box<dyn FnOnce(&Handle) -> Result<Value> + Send>;

struct Job {
    id: String,
    kind: String,
    label: String,
    source: String,
    phase: Phase,
    done: u64,
    total: u64,
    error: String,
    summary: Value,
    started: f64,
    ended: Option<f64>,
    cancellable: bool,
    cancelling: bool,
    heavy: bool,
    request: Option<Request>,
    counts: IndexMap<String, u64>,
    models: u64,
    model: String,
    log: Vec<String>,
    results: VecDeque<Value>,
    stage: Option<Stage>,
    eta: Option<Eta>,
    rate: Option<Rate>,
    stage_rate: Option<Rate>,
    dedupe: String,
    seq: i64,
    cancel: Cancel,
    work: Option<Work>,
}

impl Job {
    /// Seconds left in what the job is doing now (its current step when it has its own counter).
    fn left(&mut self) -> Option<f64> {
        let t = now();
        if let (Some(r), true) = (&mut self.stage_rate, self.stage.as_ref().is_some_and(|s| s.total > 0)) {
            return r.estimate(t);
        }
        match (&mut self.eta, &mut self.rate) {
            (Some(e), _) => e.estimate(t),
            (None, Some(r)) => r.estimate(t),
            _ => None,
        }
    }

    fn view(&mut self, position: Option<usize>) -> Value {
        let mut v = json!({
            "id": self.id, "kind": self.kind, "label": self.label, "source": self.source, "phase": self.phase,
            "done": self.done, "total": self.total, "error": self.error, "summary": self.summary,
            "started": self.started, "ended": self.ended, "cancellable": self.cancellable,
            "cancelling": self.cancelling, "heavy": self.heavy, "counts": self.counts, "models": self.models,
            "model": self.model, "stage": self.stage, "last": self.log.last().map_or("", String::as_str),
            "failed": self.counts.get("FAILED").copied().unwrap_or(0), "has_request": self.request.is_some(),
        });
        if self.phase == Phase::Running {
            v["eta"] = self.left().map(|s| s.round()).into();
            v["eta_at"] = now().into();
        }
        if self.phase == Phase::Queued {
            v["position"] = position.map_or(0, |p| p + 1).into();
        }
        v
    }

    fn read(r: &rusqlite::Row) -> rusqlite::Result<Job> {
        let text = |c: &str| Ok::<_, rusqlite::Error>(r.get::<_, Option<String>>(c)?.unwrap_or_default());
        let data = |c: &str| Ok::<Value, rusqlite::Error>(serde_json::from_str(&text(c)?).unwrap_or_default());
        let int = |c: &str| Ok::<_, rusqlite::Error>(r.get::<_, Option<i64>>(c)?.unwrap_or(0).max(0) as u64);
        let phase = text("phase")?;
        Ok(Job {
            id: r.get("id")?,
            kind: text("kind")?,
            label: text("label")?,
            source: text("source")?,
            phase: Phase::ALL
                .iter()
                .find(|p| p.1 == phase)
                .map_or(Phase::Interrupted, |p| p.0),
            done: int("done")?,
            total: int("total")?,
            error: text("error")?,
            summary: data("summary")?,
            started: r.get::<_, Option<f64>>("started")?.unwrap_or(0.0),
            ended: r.get("ended")?,
            cancellable: false,
            cancelling: false,
            heavy: int("heavy")? != 0,
            request: Request::read(&data("request")?),
            counts: serde_json::from_value(data("counts")?).unwrap_or_default(),
            models: int("models")?,
            model: text("last_model")?,
            log: serde_json::from_value(data("log")?).unwrap_or_default(),
            results: VecDeque::new(),
            stage: None,
            eta: None,
            rate: None,
            stage_rate: None,
            dedupe: String::new(),
            seq: 0,
            cancel: Cancel::default(),
            work: None,
        })
    }

    /// omni stops while the job waits or runs.
    fn interrupt(&mut self) {
        self.phase = Phase::Interrupted;
        self.ended = Some(now());
        self.cancellable = false;
        self.error = CUT_SHORT.into();
        self.work = None;
    }
}

struct State {
    jobs: HashMap<String, Job>,
    /// Heavy jobs waiting for their turn.
    queue: VecDeque<String>,
    /// Results not written to the database yet: job, rank, result.
    pending: Vec<(String, i64, Value)>,
    dirty: HashSet<String>,
    db: Connection,
}

impl State {
    fn job(&mut self, id: &str) -> Result<&mut Job, Fail> {
        self.jobs.get_mut(id).ok_or_else(|| Fail::missing("Travail inconnu"))
    }

    fn view(&mut self, id: &str) -> Option<Value> {
        let position = self.queue.iter().position(|q| q == id);
        Some(self.jobs.get_mut(id)?.view(position))
    }

    fn write(&mut self) -> rusqlite::Result<()> {
        if self.pending.is_empty() && self.dirty.is_empty() {
            return Ok(());
        }
        let tx = self.db.transaction()?;
        {
            let mut add = tx.prepare_cached("INSERT OR REPLACE INTO results VALUES(?,?,?,?,?)")?;
            for (job, seq, r) in &self.pending {
                let text = |k: &str| r[k].as_str().unwrap_or_default();
                add.execute(params![job, seq, text("status"), text("key"), r.to_string()])?;
            }
            let mut save =
                tx.prepare_cached("INSERT OR REPLACE INTO jobs VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)")?;
            for j in self.dirty.iter().filter_map(|id| self.jobs.get(id)) {
                let log = &j.log[j.log.len().saturating_sub(LOG_LINES)..];
                save.execute(params![
                    j.id,
                    j.kind,
                    j.label,
                    j.source,
                    j.phase.name(),
                    j.done as i64,
                    j.total as i64,
                    j.error,
                    j.summary.to_string(),
                    j.started,
                    j.ended,
                    j.cancellable,
                    json!(j.request).to_string(),
                    json!(j.counts).to_string(),
                    json!(log).to_string(),
                    j.models as i64,
                    j.model,
                    j.heavy
                ])?;
            }
        }
        tx.commit()?;
        self.pending.clear();
        self.dirty.clear();
        Ok(())
    }

    fn save(&mut self) {
        if let Err(e) = self.write() {
            log::error!(target: "omni.jobs", "jobs database not written: {e}");
        }
    }

    fn erase(&mut self, id: &str) {
        self.jobs.remove(id);
        self.dirty.remove(id);
        self.pending.retain(|p| p.0 != id);
        for sql in ["DELETE FROM jobs WHERE id=?", "DELETE FROM results WHERE job=?"] {
            if let Err(e) = self.db.execute(sql, [id]) {
                log::error!(target: "omni.jobs", "job not erased: {e}");
            }
        }
    }

    fn prune(&mut self) {
        let mut over: Vec<(f64, String)> = self
            .jobs
            .values()
            .filter(|j| !j.phase.live())
            .map(|j| (j.started, j.id.clone()))
            .collect();
        over.sort_by(|a, b| b.0.total_cmp(&a.0));
        for (_, id) in over.into_iter().skip(KEEP) {
            self.erase(&id);
        }
    }
}

type OnFinish = Box<dyn Fn(&Value) + Send + Sync>;

pub struct Jobs {
    state: Mutex<State>,
    changes: watch::Sender<u64>,
    /// Told of every job that ends.
    pub on_finish: OnceLock<OnFinish>,
}

/// Eight random hexadecimal digits.
fn new_id() -> String {
    let mut b = [0u8; 4];
    if getrandom::fill(&mut b).is_err() {
        b = (now().to_bits() as u32).to_le_bytes();
    }
    b.iter().map(|b| format!("{b:02x}")).collect()
}

impl Jobs {
    /// `db`: where the history lives (`None` = in memory, for tests).
    pub fn open(db: Option<&Path>) -> Result<Arc<Jobs>> {
        let db = match db {
            Some(p) => {
                std::fs::create_dir_all(p.parent().unwrap_or(p))?;
                Connection::open(p)?
            }
            None => Connection::open_in_memory()?,
        };
        db.busy_timeout(Duration::from_secs(10))?;
        db.execute_batch("PRAGMA journal_mode=WAL; PRAGMA synchronous=NORMAL;")?;
        db.execute_batch(SCHEMA)?;
        let all: Vec<Job> = db
            .prepare("SELECT * FROM jobs ORDER BY started DESC")?
            .query_map([], Job::read)?
            .collect::<rusqlite::Result<_>>()?;
        let mut state = State {
            jobs: HashMap::new(),
            queue: VecDeque::new(),
            pending: Vec::new(),
            dirty: HashSet::new(),
            db,
        };
        for mut j in all {
            if j.phase.live() {
                j.interrupt();
                state.dirty.insert(j.id.clone());
            }
            state.jobs.insert(j.id.clone(), j);
        }
        state.prune();
        state.save();
        let jobs = Arc::new(Jobs {
            state: Mutex::new(state),
            changes: watch::Sender::new(0),
            on_finish: OnceLock::new(),
        });
        let weak: Weak<Jobs> = Arc::downgrade(&jobs);
        std::thread::Builder::new()
            .name("jobs-save".into())
            .spawn(move || loop {
                std::thread::sleep(Duration::from_millis(700));
                let Some(jobs) = weak.upgrade() else { return };
                jobs.state.lock().save();
            })?;
        Ok(jobs)
    }

    /// The number changes at every change of a job.
    pub fn changes(&self) -> watch::Receiver<u64> {
        self.changes.subscribe()
    }

    /// Change a job and tell it.
    fn edit<T>(&self, id: &str, f: impl FnOnce(&mut Job) -> T) -> Option<T> {
        let mut s = self.state.lock();
        let out = f(s.jobs.get_mut(id)?);
        s.dirty.insert(id.into());
        drop(s);
        self.touch();
        Some(out)
    }
    fn touch(&self) {
        self.changes.send_modify(|v| *v += 1);
    }

    // ---- lifecycle -------------------------------------------------------------------------------------------
    /// Run `work` (now for a light job, when its turn comes for a heavy one); what it returns is the summary of the
    /// job. Returns the id of the job.
    pub fn start(
        self: &Arc<Self>,
        new: Spec,
        work: impl FnOnce(&Handle) -> Result<Value> + Send + 'static,
    ) -> Result<String, Fail> {
        let heavy = HEAVY.contains(&new.kind) || (new.kind == "character" && new.total > 1);
        let dedupe = new.dedupe.unwrap_or_else(|| match &new.request {
            Some(r) => json!([new.kind, new.source, r]).to_string(),
            None => format!("{}:{}:{}", new.kind, new.source, new.label),
        });
        let mut s = self.state.lock();
        let twin = s
            .jobs
            .values()
            .find(|j| heavy && j.heavy && j.phase.live() && j.dedupe == dedupe);
        if let Some(t) = twin {
            return Err(Fail::conflict(format!("Déjà dans la file : {}", t.label)));
        }
        let mut id = new_id();
        while s.jobs.contains_key(&id) {
            id = new_id();
        }
        let job = Job {
            id: id.clone(),
            kind: new.kind.into(),
            label: new.label,
            source: new.source,
            phase: Phase::Queued,
            done: 0,
            total: new.total,
            error: String::new(),
            summary: Value::Null,
            started: now(),
            ended: None,
            cancellable: !new.locked,
            cancelling: false,
            heavy,
            request: new.request,
            counts: IndexMap::new(),
            models: 0,
            model: String::new(),
            log: Vec::new(),
            results: VecDeque::new(),
            stage: None,
            eta: None,
            rate: None,
            stage_rate: None,
            dedupe,
            seq: 0,
            cancel: Cancel::default(),
            work: Some(Box::new(work)),
        };
        s.jobs.insert(id.clone(), job);
        s.dirty.insert(id.clone());
        s.prune();
        if heavy {
            s.queue.push_back(id.clone());
        }
        drop(s);
        self.touch();
        if heavy {
            self.pump();
        } else {
            self.launch(&id);
        }
        Ok(id)
    }

    fn launch(self: &Arc<Self>, id: &str) {
        let taken = self.edit(id, |j| {
            j.phase = Phase::Running;
            Some((j.work.take()?, j.cancel.clone()))
        });
        let Some(Some((work, cancel))) = taken else {
            return;
        };
        let handle = Handle {
            jobs: self.clone(),
            id: id.into(),
            cancel,
            steps: AtomicU32::new(0),
            step: AtomicU32::new(0),
        };
        let run = move || match logs::guarded("travail", || work(&handle)) {
            Ok(summary) => handle.jobs.finish(&handle.id, None, summary),
            Err(e) if is_cancelled(&e) => handle.jobs.finish(&handle.id, None, Value::Null),
            Err(e) => {
                log::error!(target: "omni.jobs", "job {} failed: {e:#}", handle.id);
                handle.jobs.finish(&handle.id, Some(format!("{e:#}")), Value::Null);
            }
        };
        let started = std::thread::Builder::new()
            .name(format!("job-{id}"))
            .stack_size(8 << 20)
            .spawn(run);
        if let Err(e) = started {
            self.finish(id, Some(e.to_string()), Value::Null);
        }
    }

    /// Start the next heavy job when none is running.
    fn pump(self: &Arc<Self>) {
        let next = {
            let mut s = self.state.lock();
            if s.jobs.values().any(|j| j.heavy && j.phase == Phase::Running) {
                return;
            }
            let Some(id) = s.queue.pop_front() else { return };
            if let Some(j) = s.jobs.get_mut(&id) {
                j.phase = Phase::Running; // before the lock is released: another call must not start a second one
            }
            id
        };
        self.launch(&next);
    }

    fn finish(self: &Arc<Self>, id: &str, error: Option<String>, summary: Value) {
        let view = {
            let mut s = self.state.lock();
            let Some(j) = s.jobs.get_mut(id).filter(|j| j.phase.live()) else {
                return;
            };
            j.phase = match &error {
                Some(_) => Phase::Error,
                None if j.cancel.is_set() => Phase::Cancelled,
                None => Phase::Done,
            };
            j.log.extend(error.clone());
            j.error = error.unwrap_or_default();
            j.summary = summary;
            j.ended = Some(now());
            (j.cancellable, j.cancelling, j.work) = (false, false, None);
            s.dirty.insert(id.into());
            s.save(); // a finished job is on disk before anyone is told
            s.view(id)
        };
        self.touch();
        if let (Some(tell), Some(view)) = (self.on_finish.get(), view) {
            tell(&view);
        }
        self.pump();
    }

    pub fn cancel(self: &Arc<Self>, id: &str) -> Result<Value, Fail> {
        let waiting = {
            let mut s = self.state.lock();
            let j = s.job(id)?;
            let waiting = j.phase == Phase::Queued;
            if waiting || (j.phase == Phase::Running && j.cancellable) {
                j.cancel.set();
                j.cancelling = !waiting;
            }
            if waiting {
                s.queue.retain(|q| q != id);
            }
            waiting
        };
        if waiting {
            self.finish(id, None, Value::Null);
        }
        self.touch();
        Ok(json!({"ok": true}))
    }

    pub fn move_to_front(&self, id: &str) -> Result<Value, Fail> {
        let mut s = self.state.lock();
        if !s.queue.iter().any(|q| q == id) {
            return Err(Fail::conflict("Ce travail n’est plus en attente"));
        }
        s.queue.retain(|q| q != id);
        s.queue.push_front(id.into());
        drop(s);
        self.touch();
        Ok(json!({"ok": true}))
    }

    pub fn remove(&self, id: &str) -> Result<Value, Fail> {
        let mut s = self.state.lock();
        if s.job(id)?.phase.live() {
            return Err(Fail::conflict("Ce travail n’est pas terminé"));
        }
        s.erase(id);
        drop(s);
        self.touch();
        Ok(json!({"ok": true}))
    }

    pub fn clear_finished(&self) -> Value {
        let mut s = self.state.lock();
        let ids: Vec<String> = s
            .jobs
            .values()
            .filter(|j| !j.phase.live())
            .map(|j| j.id.clone())
            .collect();
        ids.iter().for_each(|id| s.erase(id));
        drop(s);
        self.touch();
        json!({"removed": ids.len()})
    }

    /// omni is about to stop: what still runs is recorded as interrupted and can be resumed.
    pub fn shutdown(&self) {
        let mut s = self.state.lock();
        let State { jobs, dirty, queue, .. } = &mut *s;
        for j in jobs.values_mut().filter(|j| j.phase.live()) {
            j.cancel.set();
            j.interrupt();
            dirty.insert(j.id.clone());
        }
        queue.clear();
        s.save();
    }

    // ---- reading ---------------------------------------------------------------------------------------------
    pub fn get(&self, id: &str, tail: usize) -> Result<Value, Fail> {
        let mut s = self.state.lock();
        let mut v = s.view(id).ok_or_else(|| Fail::missing("Travail inconnu"))?;
        let j = s.job(id)?;
        v["log"] = json!(j.log[j.log.len().saturating_sub(60)..]);
        v["results_total"] = j.counts.values().sum::<u64>().into();
        v["results"] = j
            .results
            .iter()
            .skip(j.results.len().saturating_sub(tail))
            .cloned()
            .collect();
        Ok(v)
    }

    pub fn recent(&self, limit: usize, offset: usize) -> Vec<Value> {
        let mut s = self.state.lock();
        let mut order: Vec<(f64, String)> = s.jobs.values().map(|j| (j.started, j.id.clone())).collect();
        order.sort_by(|a, b| b.0.total_cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        order
            .into_iter()
            .skip(offset)
            .take(limit)
            .filter_map(|(_, id)| s.view(&id))
            .collect()
    }

    /// Jobs that wait or run, of this kind and game when they are given.
    pub fn live(&self, kind: &str, source: &str) -> Vec<Value> {
        let mut s = self.state.lock();
        let kept = |j: &&Job| {
            j.phase.live() && (kind.is_empty() || j.kind == kind) && (source.is_empty() || j.source == source)
        };
        let ids: Vec<String> = s.jobs.values().filter(kept).map(|j| j.id.clone()).collect();
        ids.iter().filter_map(|id| s.view(id)).collect()
    }

    /// The results of a job, those of a running one included.
    fn stored(&self, id: &str, status: &str, page: Option<(i64, i64)>) -> Result<(i64, Vec<Value>), Fail> {
        let mut s = self.state.lock();
        s.job(id)?;
        s.save();
        let mut args = vec![id.to_string()];
        let mut from = "FROM results WHERE job=?".to_string();
        if !status.is_empty() {
            from += " AND status=?";
            args.push(status.into());
        }
        let read = || -> rusqlite::Result<_> {
            let count = format!("SELECT COUNT(*) {from}");
            let total = s.db.query_row(&count, params_from_iter(&args), |r| r.get(0))?;
            let (offset, limit) = page.unwrap_or((0, -1));
            let sql = format!("SELECT data {from} ORDER BY seq LIMIT {limit} OFFSET {offset}");
            let mut q = s.db.prepare(&sql)?;
            let rows = q.query_map(params_from_iter(&args), |r| r.get::<_, String>(0))?;
            Ok((total, rows.collect::<rusqlite::Result<Vec<_>>>()?))
        };
        let (total, rows) = read().map_err(anyhow::Error::from)?;
        Ok((
            total,
            rows.iter().filter_map(|r| serde_json::from_str(r).ok()).collect(),
        ))
    }

    pub fn results(&self, id: &str, offset: usize, limit: usize, status: &str, cause: &str) -> Result<Value, Fail> {
        if cause.is_empty() {
            let (total, items) = self.stored(id, status, Some((offset as i64, limit as i64)))?;
            return Ok(json!({"total": total, "items": items}));
        }
        // the cause is derived from the result: filtered after reading
        let mut items = self.stored(id, status, None)?.1;
        items.retain(|r| cause_of(r) == cause);
        let page: Vec<&Value> = items.iter().skip(offset).take(limit).collect();
        Ok(json!({"total": items.len(), "items": page}))
    }

    /// The results of `status` grouped by cause, the biggest group first.
    pub fn report(&self, id: &str, status: &str) -> Result<Value, Fail> {
        let mut groups: IndexMap<String, Vec<Value>> = IndexMap::new();
        for r in self.stored(id, status, None)?.1 {
            groups.entry(cause_of(&r)).or_default().push(r);
        }
        groups.sort_by(|_, a, _, b| b.len().cmp(&a.len()));
        let row = |(cause, all): (String, Vec<Value>)| {
            let examples: Vec<&Value> = all.iter().take(5).map(|r| &r["key"]).collect();
            let sample: String = first_error(&all[0]).chars().take(300).collect();
            json!({"cause": cause, "count": all.len(), "examples": examples, "sample": sample})
        };
        Ok(groups.into_iter().map(row).collect())
    }

    /// The request of a job, to run again: for its failed items (`failed`, of one `cause` or all), those it never
    /// reached (`remaining`), or everything (`all`).
    pub fn again(&self, id: &str, scope: &str, cause: &str) -> Result<Request, Fail> {
        let request = self.state.lock().job(id)?.request.clone();
        let mut r = request.ok_or_else(|| Fail::bad("Ce travail ne peut pas être relancé"))?;
        let Some(field) = r.field.clone().filter(|_| scope != "all") else {
            return Ok(r);
        };
        let done = self.stored(id, if scope == "failed" { "FAILED" } else { "" }, None)?.1;
        let kept = |r: &&Value| scope != "failed" || cause.is_empty() || cause_of(r) == cause;
        let keys: HashSet<&str> = done.iter().filter(kept).filter_map(|r| r["key"].as_str()).collect();
        if let Some(list) = r.body[&field].as_array_mut() {
            list.retain(|k| keys.contains(k.as_str().unwrap_or_default()) == (scope == "failed"));
        }
        if r.body[&field].as_array().is_none_or(Vec::is_empty) {
            return Err(Fail::conflict("Rien à relancer"));
        }
        Ok(r)
    }
}

/// What a running job reports with.
pub struct Handle {
    jobs: Arc<Jobs>,
    id: String,
    pub cancel: Cancel,
    steps: AtomicU32,
    step: AtomicU32,
}

impl Handle {
    pub fn say(&self, message: &str) {
        self.jobs.edit(&self.id, |j| {
            j.log.push(message.into());
            if j.log.len() > LOG_LINES {
                j.log.drain(..100);
            }
        });
    }

    /// What the items weigh (mesh size, number of variations...) and how many run side by side: a batch that starts
    /// with its biggest items is then estimated from the first results.
    pub fn plan(&self, weights: HashMap<String, f64>, workers: usize) {
        self.jobs.edit(&self.id, |j| {
            j.eta = Some(Eta::new(j.total as usize, weights, workers, now()))
        });
    }

    pub fn count(&self, done: u64, total: u64) {
        self.jobs.edit(&self.id, |j| {
            (j.done, j.total) = (done, total);
            j.rate
                .get_or_insert_default()
                .update(done as f64, Some(total as f64), now());
        });
    }

    /// The job has this number of named steps.
    pub fn steps(&self, n: u32) {
        self.steps.store(n, Ordering::Relaxed);
    }

    /// The next step begins; with a total it has its own counter ([`step_count`](Self::step_count)).
    pub fn step(&self, label: &str, total: u64) {
        let index = self.step.fetch_add(1, Ordering::Relaxed) + 1;
        let of = self.steps.load(Ordering::Relaxed);
        self.jobs.edit(&self.id, |j| {
            j.stage = Some(Stage {
                label: label.into(),
                index,
                of,
                done: 0,
                total,
            });
            j.stage_rate = (total > 0).then(Rate::default);
            j.log.push(label.into());
        });
    }

    pub fn step_count(&self, done: u64, total: u64) {
        self.jobs.edit(&self.id, |j| {
            if let Some(s) = &mut j.stage {
                (s.done, s.total) = (done, total);
                j.stage_rate
                    .get_or_insert_default()
                    .update(done as f64, Some(total as f64), now());
            }
        });
    }

    /// One item is finished: `{key, status, model, errors, notes, seconds}`.
    pub fn result(&self, r: &Value) {
        let mut s = self.jobs.state.lock();
        let s = &mut *s;
        let Some(j) = s.jobs.get_mut(&self.id) else { return };
        j.done += 1;
        let status = r["status"].as_str().unwrap_or_default();
        *j.counts.entry(status.into()).or_default() += 1;
        let model = r["model"].as_str().unwrap_or_default();
        if !model.is_empty() && !matches!(status, "FAILED" | "SKIPPED") {
            j.models += 1;
            j.model = model.into();
        }
        let total = j.total as usize;
        let eta = j.eta.get_or_insert_with(|| Eta::new(total, HashMap::new(), 0, now()));
        eta.done(
            r["key"].as_str(),
            r["seconds"].as_f64().filter(|s| *s > 0.0),
            None,
            now(),
        );
        s.pending.push((self.id.clone(), j.seq, r.clone()));
        j.seq += 1;
        j.results.push_back(r.clone());
        if j.results.len() > RECENT {
            j.results.pop_front();
        }
        s.dirty.insert(self.id.clone());
        self.jobs.touch();
    }

    /// The same reports, as the exports and the setup steps ask for them.
    pub fn task<T>(&self, f: impl FnOnce(&Task) -> T) -> T {
        f(&Task {
            say: &|m| self.say(m),
            stage: &|label, total| self.step(label, total),
            count: &|done, total| {
                self.step_count(done, total);
                self.count(done, total);
            },
            cancel: self.cancel.clone(),
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::sync::mpsc;
    use std::time::Instant;

    fn wait(jobs: &Jobs, id: &str) -> Value {
        let t = Instant::now();
        loop {
            let j = jobs.get(id, 10).unwrap();
            if !matches!(j["phase"].as_str(), Some("queued" | "running")) {
                return j;
            }
            assert!(t.elapsed() < Duration::from_secs(20), "{j}");
            std::thread::sleep(Duration::from_millis(5));
        }
    }

    fn row(key: &str, status: &str, error: &str) -> Value {
        json!({"key": key, "status": status, "model": key, "errors": [error], "seconds": 1.0})
    }

    #[test]
    fn heavy_jobs_run_one_after_the_other() {
        let jobs = Jobs::open(None).unwrap();
        let (go, gate) = mpsc::channel::<()>();
        let a = jobs
            .start(Spec::new("props", "a", "x"), move |_| Ok(json!(gate.recv().is_ok())))
            .unwrap();
        let b = jobs.start(Spec::new("props", "b", "x"), |_| Ok(json!(2))).unwrap();
        let c = jobs.start(Spec::new("sounds", "c", "x"), |_| Ok(json!(3))).unwrap();
        assert!(jobs.start(Spec::new("props", "b", "x"), |_| Ok(Value::Null)).is_err()); // already waiting
        let light = jobs
            .start(Spec::new("character", "d", "x").total(1), |_| Ok(json!(4)))
            .unwrap();
        assert_eq!(wait(&jobs, &light)["phase"], "done");
        assert_eq!(jobs.get(&c, 0).unwrap()["position"], 2);
        jobs.move_to_front(&c).unwrap();
        assert_eq!(jobs.get(&c, 0).unwrap()["position"], 1);
        jobs.cancel(&b).unwrap();
        assert_eq!(jobs.get(&b, 0).unwrap()["phase"], "cancelled");
        assert!(jobs.remove(&a).is_err());
        go.send(()).unwrap();
        assert_eq!(wait(&jobs, &a)["summary"], true);
        assert_eq!(wait(&jobs, &c)["summary"], 3);
        assert_eq!(jobs.clear_finished()["removed"], 4);
    }

    #[test]
    fn failures_are_grouped_and_run_again() {
        let jobs = Jobs::open(None).unwrap();
        let body = json!({"keys": ["a", "b", "c", "d"], "x": 1});
        let new = Spec::new("props", "4", "g")
            .total(4)
            .request(Request::new("props", "g", body).listing("keys"));
        let id = jobs
            .start(new, |h| {
                h.result(&row("a", "OK", ""));
                h.result(&row("b", "FAILED", "studiomdl timed out after 60 s"));
                h.result(&row("c", "FAILED", "weird 12 at 0xFF"));
                panic!("broken")
            })
            .unwrap();
        let j = wait(&jobs, &id);
        assert_eq!(
            (&j["phase"], &j["failed"], &j["models"]),
            (&json!("error"), &json!(2), &json!(1))
        );
        assert_eq!(jobs.results(&id, 1, 1, "", "").unwrap()["items"][0]["key"], "b");
        assert_eq!(jobs.report(&id, "FAILED").unwrap()[1]["cause"], "weird # at #");
        let keys = |scope: &str, cause: &str| jobs.again(&id, scope, cause).unwrap().body["keys"].clone();
        assert_eq!(keys("failed", ""), json!(["b", "c"]));
        assert_eq!(keys("failed", "weird # at #"), json!(["c"]));
        assert_eq!(keys("remaining", ""), json!(["d"]));
        assert_eq!(keys("all", ""), json!(["a", "b", "c", "d"]));
    }

    #[test]
    fn history_survives_a_restart() {
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("state/jobs.sqlite");
        let (tx, gate) = mpsc::channel::<()>();
        let id = {
            let jobs = Jobs::open(Some(&db)).unwrap();
            let new = Spec::new("props", "a", "g").request(Request::new("props", "g", json!({})));
            let id = jobs.start(new, move |h| {
                h.say("hello");
                let _ = gate.recv();
                Ok(Value::Null)
            });
            let id = id.unwrap();
            while jobs.get(&id, 0).unwrap()["last"] != "hello" {
                std::thread::sleep(Duration::from_millis(2));
            }
            jobs.shutdown();
            id
        };
        let jobs = Jobs::open(Some(&db)).unwrap();
        let j = jobs.get(&id, 0).unwrap();
        assert_eq!(
            (&j["phase"], &j["last"], &j["has_request"]),
            (&json!("interrupted"), &json!("hello"), &json!(true))
        );
        drop(tx);
    }

    #[test]
    fn a_running_job_stops_when_asked() {
        let jobs = Jobs::open(None).unwrap();
        let id = jobs
            .start(Spec::new("setup", "s", ""), |h| loop {
                h.cancel.check()?;
                std::thread::sleep(Duration::from_millis(1));
            })
            .unwrap();
        jobs.cancel(&id).unwrap();
        let j = wait(&jobs, &id);
        assert_eq!((&j["phase"], &j["error"]), (&json!("cancelled"), &json!("")));
    }
}
