//! The local server: everything the interface needs, for any number of games.
//!
//! Every route of a game lives under `/api/<source id>/...` and talks to the game through [`crate::sources::Source`], so a
//! new game only implements that. The built interface is served at `/`. The desktop window and `omni-cli ui` start it
//! with [`serve`]; it only listens on this machine (see [`guard`]).

use std::collections::{HashMap, HashSet};
use std::net::{Ipv4Addr, SocketAddr};
use std::path::{Path, PathBuf};
use std::sync::{Arc, OnceLock};
use std::time::{Duration, Instant};

use anyhow::Result;
use axum::extract::{FromRequest, FromRequestParts, Request};
use axum::http::request::Parts;
use axum::http::{header, HeaderMap, HeaderValue, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::{Json, Router};
use parking_lot::Mutex;
use serde::de::DeserializeOwned;
use serde::{Deserialize, Deserializer};
use serde_json::{json, Value};
use tower_http::services::ServeFile;
use tower_service::Service;

use crate::catalog::{self, Catalog};
use crate::sources::{self, Source};
use crate::texcatalog::{self, TextureCatalog};
use crate::{config, files, games, logs, settings, setup, update};

mod characters;
mod guard;
pub mod jobs;
mod library;
mod pages;
mod props;
mod selection;
mod sounds;
mod system;
mod textures;
mod viewer;

pub use guard::cookie;
use jobs::{Jobs, Request as Again};

// ---- answers -------------------------------------------------------------------------------------------------
/// An answer that is not what was asked for; the text is shown to the user.
#[derive(Debug)]
pub struct Fail(pub StatusCode, pub String);

impl Fail {
    pub fn bad(why: impl Into<String>) -> Fail {
        Fail(StatusCode::BAD_REQUEST, why.into())
    }
    pub fn missing(why: impl Into<String>) -> Fail {
        Fail(StatusCode::NOT_FOUND, why.into())
    }
    pub fn conflict(why: impl Into<String>) -> Fail {
        Fail(StatusCode::CONFLICT, why.into())
    }
    /// A file that cannot be read.
    pub fn unreadable(why: impl Into<String>) -> Fail {
        Fail(StatusCode::UNPROCESSABLE_ENTITY, why.into())
    }
}

impl IntoResponse for Fail {
    fn into_response(self) -> Response {
        (self.0, Json(json!({"detail": self.1}))).into_response()
    }
}

impl From<anyhow::Error> for Fail {
    fn from(e: anyhow::Error) -> Fail {
        Fail(StatusCode::INTERNAL_SERVER_ERROR, format!("{e:#}"))
    }
}
impl From<std::io::Error> for Fail {
    fn from(e: std::io::Error) -> Fail {
        Fail(StatusCode::INTERNAL_SERVER_ERROR, e.to_string())
    }
}

pub type Reply<T = Value> = Result<T, Fail>;

/// Run the work of a request on a thread that may wait (disk, database, game files).
async fn off<T: Send + 'static>(f: impl FnOnce() -> Reply<T> + Send + 'static) -> Reply<T> {
    let run = move || logs::guarded("requête", || Ok(f()));
    let done = tokio::task::spawn_blocking(run).await;
    done.map_err(anyhow::Error::from)?.unwrap_or_else(|e| Err(e.into()))
}

/// [`off`], for an answer in JSON.
async fn told<T: serde::Serialize + Send + 'static>(f: impl FnOnce() -> Reply<T> + Send + 'static) -> Reply<Json<T>> {
    off(f).await.map(Json)
}

/// Query parameters; a wrong one is explained like any other error.
struct Q<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequestParts<S> for Q<T> {
    type Rejection = Fail;
    async fn from_request_parts(parts: &mut Parts, _: &S) -> Reply<Self> {
        let q = axum::extract::Query::<T>::try_from_uri(&parts.uri);
        q.map(|q| Q(q.0)).map_err(|e| Fail::unreadable(e.body_text()))
    }
}

/// A JSON body.
struct Body<T>(T);

impl<S: Send + Sync, T: DeserializeOwned> FromRequest<S> for Body<T> {
    type Rejection = Fail;
    async fn from_request(req: Request, s: &S) -> Reply<Self> {
        let body = Json::<T>::from_request(req, s).await;
        body.map(|b| Body(b.0)).map_err(|e| Fail::unreadable(e.body_text()))
    }
}

/// `1`, `true`, `on` or `yes` in a query.
fn flag<'de, D: Deserializer<'de>>(d: D) -> Result<bool, D::Error> {
    let s = String::deserialize(d)?;
    Ok(matches!(s.to_lowercase().as_str(), "1" | "true" | "on" | "yes"))
}

/// A page of a list.
#[derive(Clone, Copy, Deserialize)]
#[serde(default)]
struct Page {
    limit: usize,
    offset: usize,
}
impl Default for Page {
    fn default() -> Self {
        Page { limit: 100, offset: 0 }
    }
}

/// Send a file, or the part of it the browser asks for (sounds are read by pieces).
async fn send(asked: HeaderMap, path: PathBuf, mime: &str) -> Reply<Response> {
    let mime = mime.parse().map_err(anyhow::Error::from)?;
    let mut req = Request::new(axum::body::Body::empty());
    *req.headers_mut() = asked;
    let sent = ServeFile::new_with_mime(path, &mime).call(req).await;
    let mut r = sent.unwrap_or_else(|e| match e {}).map(axum::body::Body::new);
    r.headers_mut()
        .entry(header::CACHE_CONTROL)
        .or_insert(HeaderValue::from_static("no-cache"));
    Ok(r)
}

/// Bytes made for this request.
fn bytes(data: Vec<u8>, mime: &'static str) -> Response {
    ([(header::CONTENT_TYPE, mime)], data).into_response()
}

// ---- shared state --------------------------------------------------------------------------------------------
/// The window around the interface, when there is one.
pub trait Window: Send + Sync {
    /// Come to the front, on a page of the interface when it is not empty.
    fn show(&self, page: &str);
    /// A job ended.
    fn job_finished(&self, job: &Value);
    fn quit(&self);
}

type Models = Arc<HashSet<String>>;

pub struct App {
    pub jobs: Arc<Jobs>,
    /// Secret of this launch, given to the pages of the interface.
    pub token: String,
    pub window: OnceLock<Box<dyn Window>>,
    /// Folder of the built interface.
    web: Option<PathBuf>,
    /// Models present in the addon of each game.
    converted: Mutex<HashMap<String, (Instant, Models)>>,
    sizes: Mutex<HashMap<String, (Instant, Value)>>,
    /// Catalogs being built in the background.
    indexing: Mutex<HashSet<String>>,
    folders: Mutex<HashMap<(String, String), Arc<crate::viewer::index::Index>>>,
    exported: Mutex<HashMap<PathBuf, Arc<sounds::Exported>>>,
    libraries: Mutex<HashMap<String, Arc<sounds::Library>>>,
    previews: Mutex<HashMap<String, characters::Building>>,
}

type Shared = Arc<App>;
type S = axum::extract::State<Shared>;

impl App {
    /// `db`: the job history (`None` = in memory, for tests).
    pub fn new(db: Option<&Path>, web: Option<PathBuf>) -> Result<Shared> {
        Ok(Arc::new(App {
            jobs: Jobs::open(db)?,
            token: guard::new_token()?,
            window: OnceLock::new(),
            web: web.filter(|w| w.join("index.html").is_file() || w.join("200.html").is_file()),
            converted: Mutex::default(),
            sizes: Mutex::default(),
            indexing: Mutex::default(),
            folders: Mutex::default(),
            exported: Mutex::default(),
            libraries: Mutex::default(),
            previews: Mutex::default(),
        }))
    }

    /// The window that shows the interface.
    pub fn attach(self: &Shared, window: Box<dyn Window>) {
        let _ = self.window.set(window);
        let weak = Arc::downgrade(self);
        let _ = self.jobs.on_finish.set(Box::new(move |job| {
            if let Some(w) = weak.upgrade().as_ref().and_then(|a| a.window.get()) {
                w.job_finished(job);
            }
        }));
    }

    pub fn quit(&self) {
        match self.window.get() {
            Some(w) => w.quit(),
            None => {
                crate::instance::forget();
                std::process::exit(0)
            }
        }
    }

    // ---- games ---------------------------------------------------------------------------------------------------
    fn known(&self, sid: &str) -> Reply<()> {
        match sources::ids().iter().any(|i| i == sid) {
            true => Ok(()),
            false => Err(Fail::missing(format!("Source inconnue : {sid}"))),
        }
    }

    fn source(&self, sid: &str) -> Reply<Arc<dyn Source>> {
        self.known(sid)?;
        Ok(sources::get(sid)?)
    }

    fn capabilities(&self, sid: &str) -> Reply<Vec<String>> {
        self.known(sid)?;
        let d = sources::describe(sid)?;
        Ok(serde_json::from_value(d["capabilities"].clone()).unwrap_or_default())
    }

    /// The game, when it offers this workbench.
    fn need(&self, sid: &str, capability: &str) -> Reply<Arc<dyn Source>> {
        if !self.capabilities(sid)?.iter().any(|c| c == capability) {
            return Err(Fail::missing(format!("{sid} n’a pas d’atelier « {capability} »")));
        }
        self.source(sid)
    }

    /// Run `f` once for `name`, in the background.
    fn background(self: &Shared, name: String, f: impl FnOnce() + Send + 'static) {
        if !self.indexing.lock().insert(name.clone()) {
            return;
        }
        let me = self.clone();
        std::thread::spawn(move || {
            let _ = logs::guarded(&name, || {
                f();
                Ok(())
            });
            me.indexing.lock().remove(&name);
        });
    }

    /// The meshes of a game; read in the background the first time.
    fn catalog(self: &Shared, sid: &str) -> Reply<Arc<Catalog>> {
        let cat = catalog::of(sid)?;
        if cat.count() == 0 {
            let (source, cat) = (self.source(sid)?, cat.clone());
            self.background(format!("catalogue {sid}"), move || {
                if let Err(e) = cat.build(false, || source.catalog_rows()) {
                    log::warn!(target: "omni.server", "catalog of {}: {e:#}", source.id());
                }
            });
        }
        Ok(cat)
    }

    /// The textures of a game, `None` when it has none.
    fn textures(&self, sid: &str) -> Reply<Option<Arc<TextureCatalog>>> {
        let has = self.capabilities(sid)?.iter().any(|c| c == "textures");
        Ok(if has { Some(texcatalog::of(sid)?) } else { None })
    }

    /// Model paths (`<namespace>/<game>/...` without extension) present in the addon, refreshed every 20 s.
    fn converted(&self, sid: &str) -> Models {
        if let Some((at, m)) = self.converted.lock().get(sid) {
            if at.elapsed() < Duration::from_secs(20) {
                return m.clone();
            }
        }
        let root = config::get().addon_dir(sid).join("models");
        let path = |f: PathBuf| files::rel(&f, &root).strip_suffix(".mdl").map(String::from);
        let found: Models = Arc::new(files::walk(&root).into_iter().filter_map(path).collect());
        self.converted
            .lock()
            .insert(sid.into(), (Instant::now(), found.clone()));
        found
    }

    /// The addon of a game changed.
    fn forget_output(&self, sid: &str) {
        self.converted.lock().remove(sid);
        self.sizes.lock().remove(sid);
    }

    /// After a setup step: games, catalogs and caches are opened again, on the new data. `purge` also removes what was
    /// made from the old one.
    pub fn renew(self: &Shared, purge: bool) {
        sources::reset();
        catalog::forget();
        texcatalog::forget();
        self.converted.lock().clear();
        self.sizes.lock().clear();
        self.libraries.lock().clear();
        self.exported.lock().clear();
        self.folders.lock().clear();
        if purge {
            let c = config::get();
            for dir in files::children(&c.workspace.join("games")) {
                for name in ["catalog.sqlite", "textures.sqlite"] {
                    let _ = files::remove_file(&dir.join(name));
                }
            }
            let _ = std::fs::remove_dir_all(c.cache().join("archive"));
            for f in files::children(&c.cache()) {
                let made = [
                    "characters_",
                    "sounds_",
                    "templates_",
                    "property_names_",
                    "wwise_banks_",
                ];
                if made.iter().any(|m| files::file_name(&f).starts_with(m)) {
                    let _ = files::remove_file(&f);
                }
            }
        }
        self.warm();
    }

    /// The slow first answers (characters, catalogs) are prepared in the background.
    fn warm(self: &Shared) {
        let me = self.clone();
        std::thread::spawn(move || {
            let ready = setup::status()["ready"] == true;
            for sid in sources::ids() {
                if sid == games::BUILTIN && !ready {
                    continue; // not set up yet: nothing to read
                }
                // the routes tell what goes wrong
                let _ = logs::guarded("préparation", || {
                    let source = sources::get(&sid)?;
                    let caps = me.capabilities(&sid).unwrap_or_default();
                    let has = |c: &str| caps.iter().any(|x| x == c);
                    if has("props") {
                        let _ = me.catalog(&sid);
                    }
                    if has("characters") {
                        source.characters();
                    }
                    if has("textures") {
                        let t = texcatalog::of(&sid)?;
                        if !t.ready() {
                            t.build(|say| source.texture_index(&|m| say(m)));
                        }
                    }
                    Ok(())
                });
            }
        });
    }

    /// Launch: settings, the default game, the games updated since they were prepared, a newer omni.
    pub fn begin(self: &Shared) {
        settings::apply(&settings::load());
        games::ensure_defaults();
        for g in games::load() {
            if games::status(&g.id)["updated"] == true {
                let _ = library::prepare(self, &g.id);
            }
        }
        self.warm();
        std::thread::spawn(|| {
            if settings::flag("updates", "check") {
                update::check(false);
            }
        });
    }

    /// Run a finished job again, from its request.
    fn again(self: &Shared, r: &Again) -> Reply {
        let wrong = |e: serde_json::Error| Fail::bad(format!("Ce travail ne peut pas être relancé : {e}"));
        match r.op.as_str() {
            "props" => props::start(self, &r.sid, serde_json::from_value(r.body.clone()).map_err(wrong)?),
            "characters" => characters::start(self, &r.sid, serde_json::from_value(r.body.clone()).map_err(wrong)?),
            "sounds" => sounds::start(self, &r.sid, serde_json::from_value(r.body.clone()).map_err(wrong)?),
            "subset" => selection::start(self, serde_json::from_value(r.body.clone()).map_err(wrong)?),
            _ => Err(Fail::bad("Ce travail ne peut pas être relancé")),
        }
    }
}

/// One item of a batch, as the job panel shows it.
fn brief(r: &Value) -> Value {
    let list = |k: &str, n: usize| r[k].as_array().map_or(&[][..], |a| &a[..a.len().min(n)]).to_vec();
    let seconds = r["seconds"].as_f64().or(r["seconds"]["total"].as_f64()).unwrap_or(0.0);
    json!({"key": r["key"], "status": r["status"], "model": r["model"].as_str().unwrap_or_default(),
           "errors": list("errors", 20), "notes": list("notes", 3), "seconds": seconds})
}

/// The native dialogs of the system.
fn picked(choice: Result<String>) -> Reply {
    match choice {
        Ok(path) => Ok(json!({"path": path})),
        Err(e) => Err(Fail(
            StatusCode::NOT_IMPLEMENTED,
            format!("Sélecteur indisponible : {e:#}"),
        )),
    }
}

// ---- serving -------------------------------------------------------------------------------------------------
pub fn router(app: &Shared) -> Router {
    let api = Router::new()
        .merge(system::routes())
        .merge(library::routes())
        .merge(props::routes())
        .merge(characters::routes())
        .merge(textures::routes())
        .merge(sounds::routes())
        .merge(selection::routes())
        .merge(viewer::routes());
    api.fallback(pages::page)
        .layer(axum::middleware::from_fn_with_state(app.clone(), guard::guard))
        .with_state(app.clone())
}

/// The interface next to the program, or built in the repository.
pub fn web_folder() -> Option<PathBuf> {
    let exe = std::env::current_exe().ok()?;
    let near = exe
        .ancestors()
        .skip(1)
        .take(5)
        .flat_map(|d| [d.join("web"), d.join("web/.output/public")]);
    let asked = std::env::var_os("OMNI_WEB").map(PathBuf::from);
    asked.into_iter().chain(near).find(|d| d.join("200.html").is_file())
}

/// Listen on this machine; port 0 takes any free one.
pub async fn listen(port: u16) -> std::io::Result<tokio::net::TcpListener> {
    tokio::net::TcpListener::bind(SocketAddr::from((Ipv4Addr::LOCALHOST, port))).await
}

pub async fn serve(app: Shared, listener: tokio::net::TcpListener) -> std::io::Result<()> {
    axum::serve(listener, router(&app)).await
}

#[cfg(test)]
mod tests;
