//! The local server must only answer the omni window, never a web page the user happens to have open.
//!
//! A page on any site can send `POST http://127.0.0.1:8770/api/shutdown` (a "simple" request needs no CORS preflight) or
//! load `<img src="http://127.0.0.1:8770/api/...">`, and a page on a host name that resolves to 127.0.0.1 (DNS rebinding)
//! is even same-origin for the browser. Three checks close it:
//!
//! * `Host` must be a loopback name, so a rebound host name is refused;
//! * every `/api/*` request, GET included, carries the session cookie: a random token drawn at each launch and set
//!   (`HttpOnly; SameSite=Strict`) when the server hands out the interface's pages. A browser never sends a Strict cookie
//!   with a request started by another site, and another site cannot read it;
//! * a request that changes something must come from omni's own origin: an `Origin` header from another site, or a
//!   cross-site `Sec-Fetch-Site`, is refused.
//!
//! Without a browser, `/api/system` (is omni already open?) needs no token; the other callers read it from `run.json`.
//! `OMNI_DEV=1` also accepts the Nuxt development server (port 3000), which serves the pages itself: the token is not
//! asked for then.

use axum::extract::{Request, State};
use axum::http::uri::Authority;
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode, Uri};
use axum::middleware::Next;
use axum::response::{IntoResponse, Response};
use base64::prelude::{Engine, BASE64_URL_SAFE_NO_PAD};
use subtle::ConstantTimeEq;

use super::{Fail, Shared};

/// Answered to anyone on the machine: version and state of the tools, nothing to change.
const OPEN: &str = "/api/system";

pub fn new_token() -> anyhow::Result<String> {
    let mut b = [0u8; 32];
    getrandom::fill(&mut b).map_err(|e| anyhow::anyhow!("nombres aléatoires indisponibles : {e}"))?;
    Ok(BASE64_URL_SAFE_NO_PAD.encode(b))
}

fn loopback(host: &str) -> bool {
    ["127.0.0.1", "localhost", "[::1]"]
        .iter()
        .any(|l| l.eq_ignore_ascii_case(host))
}

fn authority(host: &str) -> Option<Authority> {
    host.parse().ok().filter(|a: &Authority| loopback(a.host()))
}

fn origin_ok(origin: &str, host: &Authority, dev: bool) -> bool {
    let Ok(uri) = origin.parse::<Uri>() else { return false };
    let own = uri.scheme_str() == Some("http") && uri.host().is_some_and(loopback);
    own && (uri.port_u16() == host.port_u16() || dev && uri.port_u16() == Some(3000))
}

fn cookie_name(port: u16) -> String {
    // cookies ignore the port, and two omni servers may run side by side
    format!("omni_session_{port}")
}

/// The `Cookie` header of a caller that is not a browser.
pub fn cookie(port: u16, token: &str) -> String {
    format!("{}={token}", cookie_name(port))
}

fn sent_token<'a>(headers: &'a HeaderMap, name: &str) -> &'a str {
    let all = headers
        .get_all(header::COOKIE)
        .iter()
        .filter_map(|v| v.to_str().ok())
        .flat_map(|v| v.split(';'));
    let mut pairs = all.filter_map(|c| c.trim().split_once('='));
    pairs.find(|(k, _)| *k == name).map_or("", |(_, v)| v)
}

fn refused(why: &str) -> Response {
    Fail(StatusCode::FORBIDDEN, why.into()).into_response()
}

pub async fn guard(State(app): State<Shared>, req: Request, next: Next) -> Response {
    let dev = std::env::var_os("OMNI_DEV").is_some();
    let headers = req.headers();
    let text = |name: &str| headers.get(name).map(|v| v.to_str().unwrap_or("?"));
    let Some(host) = text("host").and_then(authority) else {
        return refused("Hôte refusé");
    };
    let port = host.port_u16().unwrap_or(80);
    let path = req.uri().path();
    let api = path == "/api" || path.starts_with("/api/");
    if api && path != OPEN && !dev {
        let sent = sent_token(headers, &cookie_name(port));
        if !bool::from(sent.as_bytes().ct_eq(app.token.as_bytes())) {
            return refused("Session absente : ouvre omni depuis sa fenêtre");
        }
    }
    if ![Method::GET, Method::HEAD, Method::OPTIONS].contains(req.method()) {
        let ours = match (text("origin"), text("sec-fetch-site")) {
            (Some(o), _) => origin_ok(o, &host, dev),
            (None, site) => matches!(site, None | Some("same-origin" | "none")),
        };
        if !ours {
            return refused("Origine refusée");
        }
    }
    let page = !api && !path.starts_with("/_nuxt/");
    let mut answer = next.run(req).await;
    if page {
        // the interface's pages hand out the session (a 304 too: the browser may hold a previous launch's cookie)
        let set = format!("{}; HttpOnly; Path=/; SameSite=Strict", cookie(port, &app.token));
        if let Ok(v) = HeaderValue::from_str(&set) {
            answer.headers_mut().append(header::SET_COOKIE, v);
        }
    }
    answer
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_this_machine_is_trusted() {
        let host = authority("127.0.0.1:8770").unwrap();
        assert!(authority("localhost").is_some() && authority("[::1]:8770").is_some());
        assert!(authority("evil.example:8770").is_none() && authority("127.0.0.1.evil.example").is_none());
        assert!(origin_ok("http://127.0.0.1:8770", &host, false));
        assert!(origin_ok("http://localhost:3000", &host, true));
        for o in [
            "null",
            "",
            "https://127.0.0.1:8770",
            "http://127.0.0.1:3000",
            "http://evil.example:8770",
        ] {
            assert!(!origin_ok(o, &host, false), "{o}");
        }
    }
}
