//! Model viewer: browse and inspect compiled models with their materials (see [`crate::viewer`]).
//!
//! Every route reads a *root* folder: by default the addon omni writes for the game (its models then link back to what
//! they were converted from), or any folder the user adds, which is only read. `/api/view/output/...` is the viewer
//! without a game: only what the user opens.

use std::path::{Path as FsPath, PathBuf};
use std::sync::Arc;

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::Response;
use axum::routing::{delete, get, post};
use axum::{Json, Router};
use omni_formats::vtf;
use serde::Deserialize;
use serde_json::{json, Value};

use super::textures::CHANNELS;
use super::{bytes, off, picked, send, told, Fail, Reply, Shared, Q, S};
use crate::targets::source::build::prop_of_path;
use crate::text::{round_to, sha1_tag};
use crate::viewer::index::Index;
use crate::viewer::{self, animation, compiled, describe, scene, Root, VIEW};
use crate::{config, files, windows};

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/{sid}/output", get(list))
        .route("/api/{sid}/output/roots", get(roots).post(add))
        .route("/api/{sid}/output/roots/{root}", delete(remove))
        .route("/api/{sid}/output/open", post(open))
        .route("/api/{sid}/output/installed", get(installed))
        .route("/api/{sid}/output/pick", post(pick_folder))
        .route("/api/{sid}/output/pick-file", post(pick_file))
        .route("/api/{sid}/output/stats", get(stats))
        .route("/api/{sid}/output/categories", get(categories))
        .route("/api/{sid}/output/model", get(model))
        .route("/api/{sid}/output/glb", get(glb))
        .route("/api/{sid}/output/animations", get(animations))
        .route("/api/{sid}/output/animation", get(animate))
        .route("/api/{sid}/output/collision", get(collision))
        .route("/api/{sid}/output/texture", get(texture))
        .route("/api/{sid}/output/uv", get(uv))
        .route("/api/{sid}/output/reveal", post(reveal))
}

// ---- folders -------------------------------------------------------------------------------------------------
fn known(app: &Shared, sid: &str) -> Reply<()> {
    if sid == VIEW {
        return Ok(());
    }
    app.known(sid)
}

fn roots_of(app: &Shared, sid: &str) -> Reply<Vec<Root>> {
    let mut out = Vec::new();
    if sid != VIEW {
        out.push(Root {
            id: String::new(),
            path: config::get().addon_dir(sid),
            label: format!("Sortie omni · {}", app.source(sid)?.title()),
            external: false,
        });
    }
    out.extend(viewer::added());
    Ok(out)
}

fn root_of(app: &Shared, sid: &str, id: &str) -> Reply<Root> {
    roots_of(app, sid)?
        .into_iter()
        .find(|r| r.id == id)
        .ok_or_else(|| Fail::missing("Dossier inconnu"))
}

fn index_of(app: &Shared, sid: &str, id: &str) -> Reply<Arc<Index>> {
    let root = root_of(app, sid, id)?;
    let key = (sid.to_string(), root.id.clone());
    Ok(app
        .folders
        .lock()
        .entry(key)
        .or_insert_with(|| Index::new(sid, root))
        .clone())
}

async fn roots(State(app): S, Path(sid): Path<String>) -> Reply<Json<Vec<Value>>> {
    told(move || {
        let folders = app.folders.lock().clone();
        let one = |r: Root| {
            let seen = folders.get(&(sid.clone(), r.id.clone())).filter(|i| i.scanned() > 0.0);
            json!({"id": r.id, "label": r.label, "path": r.path, "external": r.external, "exists": r.path.is_dir(),
                   "models": seen.map(|i| i.rows().len())})
        };
        Ok(roots_of(&app, &sid)?.into_iter().map(one).collect())
    })
    .await
}

#[derive(Deserialize)]
struct Location {
    path: String,
}

impl Location {
    /// The path as typed or pasted: quotes, `~`.
    fn path(&self) -> PathBuf {
        let p = self.path.trim().trim_matches('"');
        match p.strip_prefix('~').map(|rest| rest.trim_start_matches(['/', '\\'])) {
            Some(rest) => std::env::home_dir().unwrap_or_default().join(rest),
            None => p.into(),
        }
    }
}

async fn add(State(app): S, Path(sid): Path<String>, Q(q): Q<Location>) -> Reply<Json<Value>> {
    told(move || {
        known(&app, &sid)?;
        let p = q.path();
        if !p.is_dir() {
            return Err(Fail::bad(format!("Ce dossier n’existe pas : {}", p.display())));
        }
        Ok(json!({"id": viewer::add(&p, &files::file_name(&files::resolve(&p)))?}))
    })
    .await
}

/// Open a folder, a `.mdl` (its addon, with that model selected) or a `.gma` archive.
async fn open(State(app): S, Path(sid): Path<String>, Q(q): Q<Location>) -> Reply<Json<Value>> {
    told(move || {
        known(&app, &sid)?;
        let p = q.path();
        if !p.exists() {
            return Err(Fail::missing(format!("Introuvable : {}", p.display())));
        }
        let t = viewer::open(&p).map_err(|e| Fail::bad(format!("{e:#}")))?;
        let id = viewer::add(&t.root, &t.label)?;
        app.folders.lock().remove(&(sid, id.clone()));
        Ok(json!({"root": id, "model": t.model, "label": t.label}))
    })
    .await
}

/// The addons installed in Garry's Mod, to open one in a click.
async fn installed(State(app): S, Path(sid): Path<String>) -> Reply<Json<Vec<Value>>> {
    told(move || {
        known(&app, &sid)?;
        Ok(viewer::installed(&config::get().gmod))
    })
    .await
}

async fn remove(State(app): S, Path((sid, id)): Path<(String, String)>) -> Reply<Json<Value>> {
    told(move || {
        known(&app, &sid)?;
        viewer::remove(&id)?;
        app.folders.lock().retain(|(_, root), _| *root != id);
        Ok(json!({"ok": true}))
    })
    .await
}

async fn pick_folder(State(app): S, Path(sid): Path<String>) -> Reply<Json<Value>> {
    told(move || {
        known(&app, &sid)?;
        picked(windows::pick_folder("Choisir un dossier de modèles (addon décompilé…)"))
    })
    .await
}

async fn pick_file(State(app): S, Path(sid): Path<String>) -> Reply<Json<Value>> {
    told(move || {
        known(&app, &sid)?;
        let kinds = "Modèles et addons Garry’s Mod";
        picked(windows::pick_file(
            "Ouvrir un modèle ou un addon",
            kinds,
            &["mdl", "gma"],
        ))
    })
    .await
}

// ---- models --------------------------------------------------------------------------------------------------
fn recent() -> String {
    "recent".into()
}
fn hundred() -> usize {
    100
}

#[derive(Deserialize)]
struct Search {
    #[serde(default)]
    q: String,
    #[serde(default)]
    kind: String,
    #[serde(default)]
    cat: String,
    #[serde(default = "recent")]
    sort: String,
    #[serde(default = "hundred")]
    limit: usize,
    #[serde(default)]
    offset: usize,
    /// 1: look at the folder first (after a conversion).
    #[serde(default)]
    fresh: i64,
    #[serde(default)]
    root: String,
}

async fn list(State(app): S, Path(sid): Path<String>, Q(s): Q<Search>) -> Reply<Json<Value>> {
    told(move || {
        let index = index_of(&app, &sid, &s.root)?;
        if s.fresh != 0 {
            index.scan();
        }
        index.refresh();
        let all = index.query(&s.q, &s.cat, &s.sort);
        let of = |kind: &str| all.iter().filter(|r| r.kind == kind).count();
        let kinds = json!({"prop": of("prop"), "character": of("character"), "model": of("model")});
        let rows: Vec<_> = all.iter().filter(|r| s.kind.is_empty() || r.kind == s.kind).collect();
        let items: Vec<_> = rows.iter().skip(s.offset).take(s.limit.min(500)).collect();
        Ok(json!({"total": rows.len(), "kinds": kinds, "scanned": index.scanned(), "items": items}))
    })
    .await
}

#[derive(Deserialize)]
struct Where {
    #[serde(default)]
    root: String,
}

async fn stats(State(app): S, Path(sid): Path<String>, Q(q): Q<Where>) -> Reply<Json<Value>> {
    told(move || {
        let index = index_of(&app, &sid, &q.root)?;
        index.refresh();
        Ok(index.stats())
    })
    .await
}

async fn categories(State(app): S, Path(sid): Path<String>, Q(q): Q<Where>) -> Reply<Json<Vec<Value>>> {
    told(move || {
        let index = index_of(&app, &sid, &q.root)?;
        index.refresh();
        Ok(index.categories())
    })
    .await
}

/// A file of a root folder.
#[derive(Deserialize)]
struct At {
    path: String,
    #[serde(default)]
    root: String,
}

/// A compiled model that exists, with the folder it is in.
struct Compiled {
    root: Root,
    rel: String,
    file: PathBuf,
}

impl Compiled {
    fn stem(&self) -> PathBuf {
        self.file.with_extension("")
    }
    /// The file next to the model with another extension.
    fn beside(&self, ext: &str) -> PathBuf {
        files::with_suffix(&self.stem(), ext)
    }
    fn need_geometry(&self) -> Reply<()> {
        let there = self.beside(".vvd").is_file() && viewer::find_vtx(&self.stem()).is_some();
        there
            .then_some(())
            .ok_or_else(|| Fail::missing("Fichiers vvd/vtx manquants"))
    }
    fn animations(&self) -> Reply<(animation::Files, PathBuf)> {
        let found = animation::Files {
            mdl: std::fs::read(&self.file)?,
            ani: std::fs::read(self.beside(".ani")).ok(),
        };
        Ok((found, viewer::asset_base(&self.root.path, &self.rel)))
    }
}

fn compiled_at(app: &Shared, sid: &str, at: At) -> Reply<Compiled> {
    let root = root_of(app, sid, &at.root)?;
    if !at.path.ends_with(".mdl") {
        return Err(Fail::bad("Ce n’est pas un modèle"));
    }
    let file = files::within(&root.path, &at.path).filter(|f| f.is_file());
    let file = file.ok_or_else(|| Fail::missing("Modèle introuvable dans ce dossier"))?;
    Ok(Compiled {
        root,
        rel: at.path,
        file,
    })
}

/// The prop of the game a model of the addon was converted from.
fn origin(app: &Shared, sid: &str, rel: &str) -> Option<Value> {
    let cfg = config::get();
    let inner = rel
        .strip_prefix(&format!("models/{}/", cfg.ns(sid)))?
        .strip_suffix(".mdl")?;
    if inner.starts_with("pm/") || app.need(sid, "props").is_err() {
        return None;
    }
    prop_of_path(&*app.catalog(sid).ok()?, &cfg, sid, inner)
}

async fn model(State(app): S, Path(sid): Path<String>, Q(at): Q<At>) -> Reply<Json<Value>> {
    told(move || {
        let m = compiled_at(&app, &sid, at)?;
        let source = if m.root.external {
            None
        } else {
            origin(&app, &sid, &m.rel)
        };
        let mut out = describe::model(&m.root, &m.rel, &config::get().ns(&sid), source).map_err(|e| {
            Fail::unreadable(format!(
                "Modèle illisible ({e:#}). Version de Source non prise en charge ?"
            ))
        })?;
        let textures = if m.root.external { None } else { app.textures(&sid)? };
        if let Some(t) = textures.filter(|t| t.ready()) {
            for x in out["materials"].as_array_mut().into_iter().flatten() {
                x["origin"] = json!(t.material_for_vmt(x["name"].as_str().unwrap_or_default())?);
            }
        }
        Ok(out)
    })
    .await
}

/// `<previews>/<source>/output/<folder>/<hash of what is shown>_<date of the file>`; older versions of the same view
/// are removed.
fn cached(
    sid: &str,
    folder: &str,
    what: &[&str],
    of: &FsPath,
    ext: &str,
    make: impl FnOnce(&FsPath) -> Reply<()>,
) -> Reply<PathBuf> {
    let hash = sha1_tag(&what.join("|"), 16);
    let changed = files::mtime(of).map_or(0, |t| files::seconds(t) as i64);
    let dir = config::get().previews().join(sid).join("output").join(folder);
    let out = dir.join(format!("{hash}_{changed}{ext}"));
    if !out.is_file() {
        for old in files::children(&dir) {
            if files::file_name(&old).starts_with(&hash) {
                let _ = files::remove_file(&old);
            }
        }
        make(&out)?;
    }
    Ok(out)
}

#[derive(Deserialize)]
struct Lod {
    path: String,
    #[serde(default)]
    root: String,
    #[serde(default)]
    lod: usize,
}

async fn glb(State(app): S, Path(sid): Path<String>, Q(q): Q<Lod>, headers: HeaderMap) -> Reply<Response> {
    let file = off(move || {
        let at = At {
            path: q.path,
            root: q.root,
        };
        let m = compiled_at(&app, &sid, at)?;
        let what = ["rust1", &m.root.id, &m.rel, &q.lod.to_string()];
        cached(&sid, "", &what, &m.file, ".glb", |out| {
            m.need_geometry()?;
            scene::write(&m.root.path, &m.rel, q.lod, out)
                .map_err(|e| Fail::unreadable(format!("Rendu impossible : {e:#}")))
        })
    })
    .await?;
    send(headers, file, "model/gltf-binary").await
}

/// The sequences the model can play: its own and those of the models it includes (Garry's Mod's `m_anm`...).
async fn animations(State(app): S, Path(sid): Path<String>, Q(at): Q<At>) -> Reply<Json<Value>> {
    told(move || {
        let (found, addon) = compiled_at(&app, &sid, at)?.animations()?;
        animation::catalog(found, &addon).map_err(|e| Fail::unreadable(format!("Animations illisibles : {e:#}")))
    })
    .await
}

#[derive(Deserialize)]
struct Sequence {
    path: String,
    #[serde(default)]
    root: String,
    source: String,
    seq: usize,
}

/// The bone transforms of one sequence, one entry per frame, on the skeleton of the model.
async fn animate(State(app): S, Path(sid): Path<String>, Q(q): Q<Sequence>) -> Reply<Json<Value>> {
    told(move || {
        let at = At {
            path: q.path,
            root: q.root,
        };
        let (found, addon) = compiled_at(&app, &sid, at)?.animations()?;
        animation::sample(found, &addon, &q.source, q.seq)
            .map_err(|e| Fail::unreadable(format!("Animation illisible : {e:#}")))
    })
    .await
}

async fn collision(State(app): S, Path(sid): Path<String>, Q(at): Q<At>) -> Reply<Json<Value>> {
    told(move || {
        let m = compiled_at(&app, &sid, at)?;
        let phy = m.beside(".phy");
        if !phy.is_file() {
            return Err(Fail::missing("Pas de modèle de collision"));
        }
        let solids = compiled::read_phy(&std::fs::read(phy)?)
            .ok()
            .filter(|s| !s.pieces.is_empty());
        let solids = solids.ok_or_else(|| Fail::missing("Modèle de collision illisible"))?;
        let model = compiled::read_mdl(&std::fs::read(&m.file)?).map_err(|e| Fail::unreadable(format!("{e:#}")))?;
        let round = |piece: Vec<f64>| piece.into_iter().map(|x| round_to(x, 5)).collect::<Vec<_>>();
        let pieces: Vec<_> = compiled::solids_in_view(&model, &solids)
            .into_iter()
            .map(round)
            .collect();
        Ok(json!({"pieces": pieces, "text": solids.text.chars().take(2000).collect::<String>()}))
    })
    .await
}

fn rgb() -> String {
    "rgb".into()
}
fn large() -> usize {
    1024
}

#[derive(Deserialize)]
struct Shown {
    path: String,
    #[serde(default)]
    root: String,
    #[serde(default = "rgb")]
    channel: String,
    #[serde(default = "large")]
    size: usize,
}

async fn texture(State(app): S, Path(sid): Path<String>, Q(q): Q<Shown>, headers: HeaderMap) -> Reply<Response> {
    let file = off(move || {
        let root = root_of(&app, &sid, &q.root)?;
        if !q.path.ends_with(".vtf") {
            return Err(Fail::bad("Ce n’est pas une texture"));
        }
        let file = files::within(&root.path, &q.path).filter(|f| f.is_file());
        let file = file.ok_or_else(|| Fail::missing("Texture introuvable dans ce dossier"))?;
        if !CHANNELS.contains(&q.channel.as_str()) {
            return Err(Fail::bad("Canal inconnu"));
        }
        let size = q.size.clamp(16, 4096);
        let shown = size.to_string();
        cached(
            &sid,
            "tex",
            &[&root.id, &q.path, &q.channel, &shown],
            &file,
            ".png",
            |out| {
                let data = std::fs::read(&file)?;
                let png = vtf::decode_vtf(&data, size).and_then(|(w, h, px)| vtf::png(&px, w, h, &q.channel, 0));
                Ok(files::write(
                    out,
                    png.map_err(|e| Fail(StatusCode::UNSUPPORTED_MEDIA_TYPE, e))?,
                )?)
            },
        )
    })
    .await?;
    send(headers, file, "image/png").await
}

#[derive(Deserialize)]
struct Layout {
    path: String,
    #[serde(default)]
    root: String,
    #[serde(default)]
    skinref: usize,
    #[serde(default = "large")]
    size: usize,
}

/// The texture coordinates of the meshes that use a material, drawn as wires.
async fn uv(State(app): S, Path(sid): Path<String>, Q(q): Q<Layout>) -> Reply<Response> {
    let png = off(move || {
        let at = At {
            path: q.path,
            root: q.root,
        };
        let m = compiled_at(&app, &sid, at)?;
        m.need_geometry()?;
        let (_, g) = scene::load(&m.root.path, &m.rel, 0).map_err(|e| Fail::unreadable(format!("{e:#}")))?;
        let size = q.size.clamp(64, 4096);
        Ok(vtf::encode_png(&scene::layout(&g, q.skinref, size), size, size))
    })
    .await?;
    Ok(bytes(png, "image/png"))
}

async fn reveal(State(app): S, Path(sid): Path<String>, Q(at): Q<At>) -> Reply<Json<Value>> {
    told(move || {
        let root = root_of(&app, &sid, &at.root)?;
        let file = files::within(&root.path, &at.path).filter(|f| f.exists());
        windows::reveal(&file.ok_or_else(|| Fail::missing("Introuvable"))?)?;
        Ok(json!({"ok": true}))
    })
    .await
}
