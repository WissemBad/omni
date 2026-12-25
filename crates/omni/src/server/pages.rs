//! The built interface: its files, and its shell for the addresses it resolves itself (deep links, reloads).

use axum::body::Body;
use axum::extract::{Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use tower_http::services::{ServeDir, ServeFile};
use tower_service::Service;

use super::{Fail, Shared};

const NOT_BUILT: &str = "<meta charset=utf-8><body style='font:16px system-ui;padding:2rem'><h2>omni</h2>\
    <p>Interface non construite. <code>cd web &amp;&amp; bun install &amp;&amp; bun run build</code> puis relancer omni.</p>";

pub async fn page(State(app): State<Shared>, req: Request) -> Response {
    if req.uri().path().starts_with("/api/") {
        return Fail::missing("Not Found").into_response();
    }
    let Some(web) = &app.web else {
        return Html(NOT_BUILT).into_response();
    };
    let path = req.uri().path().to_string();
    let hashed = path.starts_with("/_nuxt/");
    let file = path.rsplit('/').next().is_some_and(|name| name.contains('.'));
    let headers = req.headers().clone();
    let sent = ServeDir::new(web).call(req).await;
    let mut answer = sent.unwrap_or_else(|e| match e {}).map(Body::new);
    if answer.status() == StatusCode::NOT_FOUND && !hashed && !file {
        let mut again = Request::new(Body::empty());
        *again.headers_mut() = headers;
        let shell = ServeFile::new(web.join("200.html")).call(again).await;
        answer = shell.unwrap_or_else(|e| match e {}).map(Body::new);
    }
    // the shell must be read again after an update; the name of the other files changes with their content
    let keep = if hashed {
        "public, max-age=31536000, immutable"
    } else {
        "no-cache"
    };
    answer
        .headers_mut()
        .insert(header::CACHE_CONTROL, HeaderValue::from_static(keep));
    answer
}
