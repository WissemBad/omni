//! Textures workbench: every texture of a game, its preview (any channel, any size), who uses it, its export.

use std::path::PathBuf;

use axum::extract::{Path, State};
use axum::http::{header, HeaderMap, HeaderValue};
use axum::response::Response;
use axum::routing::{get, post};
use axum::{Json, Router};
use serde::Deserialize;
use serde_json::{json, Value};

use super::jobs::Spec;
use super::props::{checked, complete};
use super::{bytes, off, send, told, Fail, Reply, Shared, Q, S};
use crate::sources::Source;
use crate::targets::source::build::model_path;
use crate::texcatalog::{Filter, TextureCatalog};
use crate::{config, files, windows};

pub const CHANNELS: [&str; 6] = ["rgb", "rgba", "r", "g", "b", "a"];
/// Larger than any texture: the full size.
const FULL: usize = 16384;

pub fn routes() -> Router<Shared> {
    Router::new()
        .route("/api/{sid}/textures", get(list))
        .route("/api/{sid}/textures/status", get(status))
        .route("/api/{sid}/textures/rebuild", post(rebuild))
        .route("/api/{sid}/textures/categories", get(categories))
        .route("/api/{sid}/textures/{key}", get(details))
        .route("/api/{sid}/textures/{key}/image", get(image))
        .route("/api/{sid}/textures/{key}/download", get(download))
        .route("/api/{sid}/textures/{key}/export", post(export))
        .route("/api/{sid}/models/{key}/textures", get(of_model))
}

fn open(app: &Shared, sid: &str) -> Reply<(std::sync::Arc<dyn Source>, std::sync::Arc<TextureCatalog>)> {
    let source = app.need(sid, "textures")?;
    let cat = app
        .textures(sid)?
        .ok_or_else(|| Fail::missing("Pas de catalogue de textures"))?;
    Ok((source, cat))
}

/// Whether the catalog is ready, and its figures.
pub fn state(c: &TextureCatalog) -> Reply {
    let ready = c.ready();
    let mut out = json!({"ready": ready, "building": c.building(), "progress": c.progress(), "error": c.error()});
    if ready {
        complete(&mut out, c.stats()?);
    }
    Ok(out)
}

async fn status(State(app): S, Path(sid): Path<String>) -> Reply<Json<Value>> {
    told(move || state(&open(&app, &sid)?.1)).await
}

async fn rebuild(State(app): S, Path(sid): Path<String>) -> Reply<Json<Value>> {
    told(move || {
        let (source, cat) = open(&app, &sid)?;
        let id = app
            .jobs
            .start(Spec::new("textures", "Index des textures", &sid).locked(), move |h| {
                cat.build(|say| {
                    source.texture_index(&|m| {
                        say(m);
                        h.say(m);
                    })
                });
                anyhow::ensure!(cat.error().is_empty(), "{}", cat.error());
                cat.stats()
            })?;
        Ok(json!({"job": id}))
    })
    .await
}

async fn categories(State(app): S, Path(sid): Path<String>) -> Reply<Json<Vec<Value>>> {
    told(move || {
        let cat = open(&app, &sid)?.1;
        Ok(if cat.ready() { cat.categories()? } else { Vec::new() })
    })
    .await
}

#[derive(Deserialize)]
#[serde(default)]
struct Search {
    q: String,
    folder: String,
    fmt: String,
    role: String,
    usage: String,
    min_size: i64,
    sort: String,
    limit: i64,
    offset: i64,
}
impl Default for Search {
    fn default() -> Self {
        let f = Filter::default();
        Search {
            q: f.q,
            folder: f.folder,
            fmt: f.fmt,
            role: f.role,
            usage: f.usage,
            min_size: 0,
            sort: "name".into(),
            limit: 200,
            offset: 0,
        }
    }
}

async fn list(State(app): S, Path(sid): Path<String>, Q(s): Q<Search>) -> Reply<Json<Value>> {
    told(move || {
        let (source, cat) = open(&app, &sid)?;
        if !cat.ready() {
            let c = cat.clone();
            app.background(format!("textures {sid}"), move || {
                c.build(|say| source.texture_index(&|m| say(m)))
            });
            return Ok(
                json!({"total": 0, "items": [], "facets": {"fmt": [], "role": []}, "building": true,
                             "progress": cat.progress()}),
            );
        }
        let facets = cat.facets(&s.q, &s.folder, &s.usage)?;
        let filter = Filter {
            q: s.q,
            folder: s.folder,
            fmt: s.fmt,
            role: s.role,
            usage: s.usage,
            min_size: s.min_size,
        };
        let (total, items) = cat.search(&filter, &s.sort, s.limit.clamp(0, 500), s.offset.max(0))?;
        Ok(json!({"total": total, "items": items, "facets": facets, "building": false}))
    })
    .await
}

/// A texture, the materials that use it and the models that use them.
async fn details(State(app): S, Path((sid, key)): Path<(String, String)>) -> Reply<Json<Value>> {
    told(move || {
        let (source, cat) = open(&app, &sid)?;
        let mut out = cat.get(&key)?.ok_or_else(|| Fail::missing("Texture inconnue"))?;
        let (materials, users) = cat.users(&key, 500)?;
        let mut models = Vec::new();
        if app.need(&sid, "props").is_ok() {
            let (props, conv, c) = (app.catalog(&sid)?, app.converted(&sid), config::get());
            for a in users.iter().filter_map(|k| props.get(k)) {
                let done = conv.contains(&model_path(&c, &sid, &a.rel, &a.key));
                models.push(json!({"key": a.key, "rel": a.rel, "cat": a.cat, "converted": done}));
            }
        }
        models.sort_by(|a, b| a["rel"].as_str().cmp(&b["rel"].as_str()));
        out["game_path"] = source.resource_path(&key).into();
        out["materials"] = json!(materials);
        out["models"] = json!(models);
        out["model_count"] = users.len().into();
        Ok(out)
    })
    .await
}

fn is_normal(row: Option<&Value>) -> bool {
    row.is_some_and(|r| matches!(r["role"].as_str(), Some("normal" | "detail_normal")))
}

fn channel(name: Option<String>, usual: &str) -> Reply<String> {
    let name = name.unwrap_or_else(|| usual.into());
    let known = CHANNELS.contains(&name.as_str());
    known.then_some(name).ok_or_else(|| Fail::bad("Canal inconnu"))
}

#[derive(Deserialize)]
struct View {
    channel: Option<String>,
    size: Option<usize>,
    /// 1 or 0: a normal map or not; decided from its role otherwise (its blue channel is rebuilt).
    #[serde(default)]
    normal: Option<i64>,
}

async fn image(
    State(app): S,
    Path((sid, key)): Path<(String, String)>,
    Q(v): Q<View>,
    headers: HeaderMap,
) -> Reply<Response> {
    let file = off(move || {
        let (source, cat) = open(&app, &sid)?;
        let (key, channel) = (checked(&key)?, channel(v.channel, "rgb")?);
        let size = v.size.unwrap_or(512).clamp(16, 8192);
        let normal = match v.normal {
            Some(n) if n >= 0 => n > 0,
            _ => is_normal(cat.get(&key)?.as_ref()),
        };
        let name = format!("{key}_{channel}_{size}_{}.png", i32::from(normal));
        let file = config::get().previews().join(&sid).join("srctex").join(name);
        if !file.is_file() {
            let png = source.texture_png(&key, &channel, size, normal);
            files::write(&file, png.map_err(|e| Fail::unreadable(format!("{e:#}")))?)?;
        }
        Ok(file)
    })
    .await?;
    let mut answer = send(headers, file, "image/png").await?;
    answer
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static("max-age=86400"));
    Ok(answer)
}

/// The full-size PNG of a texture, the name of its file and its folder.
fn whole(app: &Shared, sid: &str, key: &str, channel: &str) -> Reply<(Vec<u8>, String, String)> {
    let (source, cat) = open(app, sid)?;
    let key = checked(key)?;
    let row = cat.get(&key)?;
    let text = |k: &str| row.as_ref().and_then(|r| r[k].as_str()).unwrap_or_default().to_string();
    let png = source.texture_png(&key, channel, FULL, is_normal(row.as_ref()));
    let png = png.map_err(|e| Fail::unreadable(format!("{e:#}")))?;
    let mut name = String::new();
    for c in text("name").chars() {
        match c {
            c if c.is_ascii_alphanumeric() || "_.-".contains(c) => name.push(c),
            _ if !name.ends_with('_') => name.push('_'),
            _ => {}
        }
    }
    let name = match name.trim_matches('_') {
        "" => key.clone(),
        n => n.into(),
    };
    Ok((png, format!("{name}_{}.png", key[10..].to_lowercase()), text("folder")))
}

async fn download(State(app): S, Path((sid, key)): Path<(String, String)>, Q(v): Q<View>) -> Reply<Response> {
    let channel = channel(v.channel, "rgba")?;
    let (png, name, _) = off(move || whole(&app, &sid, &key, &channel)).await?;
    let mut answer = bytes(png, "image/png");
    let sent = HeaderValue::from_str(&format!("attachment; filename=\"{name}\"")).map_err(anyhow::Error::from)?;
    answer.headers_mut().insert(header::CONTENT_DISPOSITION, sent);
    Ok(answer)
}

/// Write the full-size PNG in the exports of the game and show it in the Explorer.
async fn export(State(app): S, Path((sid, key)): Path<(String, String)>) -> Reply<Json<Value>> {
    told(move || {
        let (png, name, folder) = whole(&app, &sid, &key, "rgba")?;
        let dir = config::get().textures_dir(&sid);
        let folder: PathBuf = files::within(&dir, &folder).unwrap_or_else(|| dir.join("misc"));
        let file = folder.join(name);
        files::write(&file, png)?;
        let _ = windows::reveal(&file);
        Ok(json!({"path": file}))
    })
    .await
}

/// Every texture of the game a mesh uses, through its materials.
async fn of_model(State(app): S, Path((sid, key)): Path<(String, String)>) -> Reply<Json<Vec<Value>>> {
    told(move || {
        let cat = open(&app, &sid)?.1;
        Ok(if cat.ready() {
            cat.textures_of_model(&key)?
        } else {
            Vec::new()
        })
    })
    .await
}
