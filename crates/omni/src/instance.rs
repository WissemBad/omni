//! One omni at a time: the local server of this process, and how to find the one that is already running.

use std::net::Ipv4Addr;
use std::path::{Path, PathBuf};
use std::time::Duration;

use anyhow::{anyhow, Result};
use serde_json::{json, Value};

use crate::server::{self, App};
use crate::{config, files, logs, relocate, settings, VERSION};

pub const PORT: u16 = 8770;
/// Ports tried after the one asked for.
const TRIES: u16 = 30;

/// Port and session of the running omni, for the next one that is started.
fn run_file() -> PathBuf {
    config::get().state_dir().join("run.json")
}

/// Before anything of the workspace is opened: move the Omni folder when that was asked for, use the saved settings,
/// start the log.
pub fn begin(console: bool) {
    let moved = relocate::finish_pending();
    settings::apply(&settings::load());
    logs::setup(console);
    if let Err(e) = moved {
        log::warn!(target: "omni", "data move skipped: {e:#}");
    }
}

pub struct Server {
    pub app: std::sync::Arc<App>,
    pub url: String,
    runtime: tokio::runtime::Runtime,
}

impl Server {
    /// Serve the interface on `port`, or on the next free one.
    pub fn start(port: u16) -> Result<Server> {
        let runtime = tokio::runtime::Builder::new_multi_thread()
            .worker_threads(2)
            .enable_all()
            .build()?;
        let app = App::new(Some(&config::get().jobs_db()), server::web_folder())?;
        let listener = runtime.block_on(async {
            for p in port..port.saturating_add(TRIES) {
                if let Ok(l) = server::listen(p).await {
                    return Ok(l);
                }
            }
            Err(anyhow!(
                "aucun port libre entre {port} et {}",
                port.saturating_add(TRIES - 1)
            ))
        })?;
        let port = listener.local_addr()?.port();
        let run = json!({"pid": std::process::id(), "port": port, "token": app.token});
        if let Err(e) = files::write_json(&run_file(), &run) {
            log::warn!("run.json: {e}");
        }
        let served = app.clone();
        runtime.spawn(async move {
            if let Err(e) = server::serve(served, listener).await {
                log::error!("server: {e}");
            }
        });
        app.begin();
        let url = format!("http://{}:{port}", Ipv4Addr::LOCALHOST);
        Ok(Server { app, url, runtime })
    }

    /// Wait until the user stops the program (Ctrl+C); the interface can also end it.
    pub fn wait(&self) {
        let _ = self.runtime.block_on(tokio::signal::ctrl_c());
        self.stop();
    }

    /// Cut the jobs short and forget this launch.
    pub fn stop(&self) {
        self.app.jobs.shutdown();
        forget();
    }
}

/// This process does not serve the interface any more.
pub(crate) fn forget() {
    let ours = files::read_json(&run_file()).is_some_and(|r| r["pid"] == std::process::id());
    if ours {
        let _ = files::remove_file(&run_file());
    }
}

/// A request to the omni of this machine, with its session.
fn ask(method: &str, port: u16, token: &str, path: &str) -> Result<Value> {
    let agent = ureq::Agent::config_builder()
        .timeout_global(Some(Duration::from_secs(2)))
        .proxy(None)
        .build()
        .new_agent();
    let request = ureq::http::Request::builder()
        .method(method)
        .uri(format!("http://{}:{port}{path}", Ipv4Addr::LOCALHOST))
        .header("Cookie", server::cookie(port, token))
        .body(())?;
    let mut answer = agent.run(request)?;
    Ok(serde_json::from_str(&answer.body_mut().read_to_string()?)?)
}

/// Port and session of the omni written in `run.json`, running or not.
fn last() -> Option<(u16, String)> {
    let run = files::read_json(&run_file())?;
    Some((
        run["port"].as_u64()?.try_into().ok()?,
        run["token"].as_str()?.to_string(),
    ))
}

/// Address of an omni of this version that is already serving the interface.
pub fn running(port: u16) -> Option<String> {
    let serves = |p: &u16| ask("GET", *p, "", "/api/system").is_ok_and(|s| s["version"] == VERSION);
    let found = last().map(|(p, _)| p).into_iter().chain([port]).find(serves)?;
    Some(format!("http://{}:{found}", Ipv4Addr::LOCALHOST))
}

/// Ask the omni that is running to show its window, on `page`. It may still be starting: wait a little.
pub fn focus(page: &str) -> bool {
    let query = format!("/api/focus?path={}", encode(page));
    (0..40).any(|i| {
        if i > 0 {
            std::thread::sleep(Duration::from_millis(500));
        }
        last().is_some_and(|(port, token)| ask("POST", port, &token, &query).is_ok_and(|a| a["ok"] == true))
    })
}

fn encode(text: &str) -> String {
    let mut out = String::new();
    for b in text.bytes() {
        match b {
            b'a'..=b'z' | b'A'..=b'Z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' | b'/' => out.push(b.into()),
            _ => out += &format!("%{b:02X}"),
        }
    }
    out
}

/// The page that opens a folder, a `.mdl` or a `.gma` in the viewer without a game.
pub fn view_page(target: &Path) -> String {
    if target.as_os_str().is_empty() {
        return "/view".into();
    }
    format!("/view?open={}", encode(&files::resolve(target).display().to_string()))
}

/// A path the user means to open (not a command): a `.mdl` or `.gma` file, or a folder given as a path.
pub fn openable(arg: &str) -> bool {
    let p = Path::new(arg);
    match files::ext(p).as_str() {
        ".mdl" | ".gma" => p.is_file(),
        _ => !arg.starts_with('-') && arg.contains(['/', '\\']) && p.is_dir(),
    }
}

/// The page that a launch asks for: the viewer on a path (a double-click, `view <path>`) or alone (`view`), else the home.
pub fn asked_page(args: &[String]) -> String {
    match args.iter().find(|a| openable(a)) {
        Some(a) => view_page(Path::new(a)),
        None if args.first().is_some_and(|a| a == "view") => view_page(Path::new("")),
        None => "/".into(),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn what_is_opened_is_a_path() {
        let d = tempfile::tempdir().unwrap();
        let f = d.path().join("un modèle.mdl");
        std::fs::write(&f, "x").unwrap();
        assert!(openable(&f.display().to_string()) && openable(&d.path().display().to_string()));
        assert!(!openable("ui") && !openable("--version") && !openable("gone.mdl"));
        assert_eq!(view_page(Path::new("")), "/view");
        assert!(view_page(&f).ends_with("un%20mod%C3%A8le.mdl"));
        let page = |args: &[&str]| asked_page(&args.iter().map(|a| a.to_string()).collect::<Vec<_>>());
        let path = f.display().to_string();
        assert_eq!(
            (page(&[]), page(&["view"]), page(&["view", "gone.mdl"])),
            ("/".into(), "/view".into(), "/view".into())
        );
        assert_eq!((page(&[&path]), page(&["view", &path])), (view_page(&f), view_page(&f)));
    }
}
