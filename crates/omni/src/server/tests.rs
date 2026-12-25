//! The routes as the window calls them, on a library without any game.

use axum::body::{to_bytes, Body};
use axum::http::{header, Method, Request, StatusCode};

use super::*;

const HOST: &str = "127.0.0.1:8770";

struct Client {
    app: Shared,
    router: Router,
}

struct Answer {
    status: StatusCode,
    headers: HeaderMap,
    body: Vec<u8>,
}

impl Answer {
    fn json(&self) -> Value {
        serde_json::from_slice(&self.body).unwrap_or(Value::Null)
    }
    fn text(&self) -> String {
        String::from_utf8_lossy(&self.body).into_owned()
    }
}

impl Client {
    fn new(web: Option<PathBuf>) -> Client {
        let app = App::new(None, web).unwrap();
        Client {
            router: router(&app),
            app,
        }
    }

    async fn send(&self, method: Method, path: &str, headers: &[(&str, &str)], body: Option<Value>) -> Answer {
        let mut req = Request::builder().method(method).uri(path);
        for (k, v) in headers {
            req = req.header(*k, *v);
        }
        if body.is_some() {
            req = req.header("content-type", "application/json");
        }
        let body = body.map_or_else(Body::empty, |b| Body::from(b.to_string()));
        let answer = self.router.clone().call(req.body(body).unwrap()).await.unwrap();
        let (parts, body) = answer.into_parts();
        Answer {
            status: parts.status,
            headers: parts.headers,
            body: to_bytes(body, usize::MAX).await.unwrap().to_vec(),
        }
    }

    async fn get(&self, path: &str) -> Answer {
        let cookie = cookie(8770, &self.app.token);
        self.send(Method::GET, path, &[("host", HOST), ("cookie", &cookie)], None)
            .await
    }

    async fn write(&self, method: Method, path: &str, body: Value) -> Answer {
        let cookie = cookie(8770, &self.app.token);
        let origin = format!("http://{HOST}");
        self.send(
            method,
            path,
            &[("host", HOST), ("cookie", &cookie), ("origin", &origin)],
            Some(body),
        )
        .await
    }
}

#[tokio::test]
async fn only_the_window_is_answered() {
    let c = Client::new(None);
    let page = c.send(Method::GET, "/", &[("host", HOST)], None).await;
    let set = page.headers[header::SET_COOKIE].to_str().unwrap().to_string();
    assert!(
        set.starts_with(&cookie(8770, &c.app.token)) && set.contains("HttpOnly") && set.contains("SameSite=Strict")
    );
    assert_ne!(c.app.token, Client::new(None).app.token);

    // no cookie, no answer; the state of the tools is open to the programs of this machine
    assert_eq!(
        c.send(Method::GET, "/api/sources", &[("host", HOST)], None)
            .await
            .status,
        StatusCode::FORBIDDEN
    );
    assert_eq!(
        c.send(Method::GET, "/api/system", &[("host", HOST)], None).await.status,
        StatusCode::OK
    );
    assert_eq!(c.get("/api/sources").await.status, StatusCode::OK);

    // a host name that resolves to this machine
    let cookie = cookie(8770, &c.app.token);
    let rebound = [("host", "evil.example:8770"), ("cookie", cookie.as_str())];
    assert_eq!(
        c.send(Method::GET, "/api/sources", &rebound, None).await.status,
        StatusCode::FORBIDDEN
    );
    // another site
    for (k, v) in [
        ("origin", "https://evil.example"),
        ("origin", "null"),
        ("sec-fetch-site", "cross-site"),
    ] {
        let sent = [("host", HOST), ("cookie", cookie.as_str()), (k, v)];
        let a = c.send(Method::POST, "/api/jobs/clear", &sent, None).await;
        assert_eq!(a.status, StatusCode::FORBIDDEN, "{k}: {v}");
    }
    let sent = [
        ("host", HOST),
        ("cookie", cookie.as_str()),
        ("sec-fetch-site", "same-origin"),
    ];
    assert_eq!(
        c.send(Method::POST, "/api/jobs/clear", &sent, None).await.status,
        StatusCode::OK
    );
}

#[tokio::test]
async fn the_interface_is_served() {
    let d = tempfile::tempdir().unwrap();
    for (name, text) in [("index.html", "home"), ("200.html", "shell"), ("_nuxt/a.js", "js")] {
        files::write(&d.path().join(name), text).unwrap();
    }
    let c = Client::new(Some(d.path().into()));
    assert_eq!(c.get("/").await.text(), "home");
    let deep = c.get("/hitman3/props").await;
    assert_eq!((deep.status, deep.text().as_str()), (StatusCode::OK, "shell"));
    let js = c.get("/_nuxt/a.js").await;
    assert!(js.headers[header::CACHE_CONTROL]
        .to_str()
        .unwrap()
        .contains("immutable"));
    assert!(js.headers.get(header::SET_COOKIE).is_none());
    assert_eq!(c.get("/_nuxt/gone.js").await.status, StatusCode::NOT_FOUND);
    assert_eq!(c.get("/..%2f..%2fetc/passwd").await.text(), "shell");
}

#[tokio::test]
async fn unknown_things_are_missing() {
    let c = Client::new(None);
    for path in [
        "/api/nope",
        "/api/nope/props",
        "/api/nope/output",
        "/api/jobs/nope",
        "/api/view/output/model?path=a.mdl&root=x",
    ] {
        let a = c.get(path).await;
        assert_eq!(a.status, StatusCode::NOT_FOUND, "{path}");
        assert!(a.json()["detail"].is_string(), "{path}");
    }
    let a = c.get("/api/view/output/model").await;
    assert_eq!(a.status, StatusCode::UNPROCESSABLE_ENTITY);
    assert!(a.json()["detail"].is_string());
}

#[tokio::test]
async fn places_outside_omni_are_checked() {
    let d = tempfile::tempdir().unwrap();
    let c = Client::new(None);
    let gone = d.path().join("gone").display().to_string();
    for (key, path) in [
        ("game", gone.as_str()),
        ("gmod", &gone),
        ("studiomdl", "/bin/sh"),
        ("studiomdl", "studiomdl.exe"),
    ] {
        for route in [("/api/setup/paths", Method::POST), ("/api/settings", Method::PUT)] {
            let body = if route.0.ends_with("paths") {
                json!({key: path})
            } else {
                json!({"paths": {key: path}})
            };
            let a = c.write(route.1, route.0, body).await;
            assert_eq!(a.status, StatusCode::BAD_REQUEST, "{key} {}", a.text());
        }
    }
}

#[tokio::test]
async fn an_added_folder_is_browsed() {
    let d = tempfile::tempdir().unwrap();
    let root = files::resolve(d.path());
    files::write(&root.join("addon/models/props/chair.mdl"), "not a model").unwrap();
    files::write(&root.join("secret.vtf"), "x").unwrap();
    let c = Client::new(None);
    let path = root.join("addon/models/props/chair.mdl").display().to_string();
    let opened = c
        .write(Method::POST, &format!("/api/view/output/open?path={path}"), Value::Null)
        .await
        .json();
    assert_eq!(opened["model"], "models/props/chair.mdl");
    let id = opened["root"].as_str().unwrap();

    let list = c.get(&format!("/api/view/output?root={id}&q=chair")).await.json();
    assert_eq!(
        (&list["total"], &list["items"][0]["kind"]),
        (&json!(1), &json!("model"))
    );
    let roots = c.get("/api/view/output/roots").await.json();
    assert!(
        roots
            .as_array()
            .unwrap()
            .iter()
            .any(|r| r["id"] == id && r["models"] == 1),
        "{roots}"
    );
    let read = c
        .get(&format!("/api/view/output/model?root={id}&path=models/props/chair.mdl"))
        .await;
    assert_eq!(read.status, StatusCode::UNPROCESSABLE_ENTITY, "{}", read.text());
    let out = c
        .get(&format!("/api/view/output/texture?root={id}&path=../secret.vtf"))
        .await;
    assert_eq!(out.status, StatusCode::NOT_FOUND);

    c.write(Method::DELETE, &format!("/api/view/output/roots/{id}"), Value::Null)
        .await;
    assert_eq!(
        c.get(&format!("/api/view/output?root={id}")).await.status,
        StatusCode::NOT_FOUND
    );
}

#[tokio::test]
async fn a_list_of_models_is_explained() {
    let c = Client::new(None);
    let body = json!({"text": "models/omni/x/chair.mdl\n# a comment\n"});
    let a = c.write(Method::POST, "/api/subset/resolve", body).await.json();
    assert_eq!((&a["total"], &a["missing"]), (&json!(1), &json!(1)), "{a}");
    let empty = c.write(Method::POST, "/api/subset/resolve", json!({"text": ""})).await;
    assert_eq!(empty.status, StatusCode::BAD_REQUEST);
}
