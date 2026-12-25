//! Run a built `omni-cli` on the synthetic game, in a throwaway Omni folder.

use std::path::Path;
use std::process::{Child, Command, Stdio};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context, Result};
use serde_json::{json, Value};
use ureq::Agent;

/// A process that does not outlive the check.
struct Running(Child);

impl Drop for Running {
    fn drop(&mut self) {
        let _ = self.0.kill();
        let _ = self.0.wait();
    }
}

struct Api {
    agent: Agent,
    base: String,
    cookie: String,
}

impl Api {
    fn ask(&self, method: &str, path: &str) -> Result<(u16, Vec<u8>)> {
        let request = ureq::http::Request::builder()
            .method(method)
            .uri(format!("{}{path}", self.base))
            .header("Cookie", &self.cookie)
            .body(())?;
        let mut answer = self.agent.run(request)?;
        Ok((answer.status().as_u16(), answer.body_mut().read_to_vec()?))
    }

    fn json(&self, path: &str) -> Result<Value> {
        let (status, body) = self.ask("GET", path)?;
        ensure!(
            status == 200,
            "{path}: status {status}, {}",
            String::from_utf8_lossy(&body)
        );
        Ok(serde_json::from_slice(&body)?)
    }
}

/// Wait for something, thirty seconds at most.
fn wait<T>(what: &str, mut found: impl FnMut() -> Result<Option<T>>) -> Result<T> {
    let start = Instant::now();
    loop {
        if let Some(v) = found()? {
            return Ok(v);
        }
        if start.elapsed() > Duration::from_secs(30) {
            bail!("{what}: nothing after 30 s");
        }
        std::thread::sleep(Duration::from_millis(100));
    }
}

/// Put the synthetic game in the library of `home`, with its names, as its preparation leaves them (which downloads).
pub fn install(home: &Path) -> Result<()> {
    let game = home.join("HITMAN 3");
    super::write(&game)?;
    let workspace = home.join("workspace");
    let names = workspace.join("games").join("hitman3").join("names");
    std::fs::create_dir_all(&names)?;
    std::fs::write(names.join("hash_list.txt"), super::NAMES)?;
    std::fs::create_dir_all(workspace.join("config"))?;
    let library = json!([{
        "id": "hitman3", "profile": "hitman3", "engine": "glacier", "title": "HITMAN World of Assassination",
        "root": game, "capabilities": ["props", "characters", "textures", "sounds"], "supported": true,
    }]);
    std::fs::write(workspace.join("config").join("games.json"), library.to_string())?;
    Ok(())
}

/// Run a command of omni and return what it prints.
pub fn run(cli: &Path, home: &Path, args: &[&str]) -> Result<String> {
    let done = Command::new(cli).args(args).env("OMNI_HOME", home).output()?;
    let text = String::from_utf8_lossy(&[done.stdout, done.stderr].concat()).into_owned();
    ensure!(done.status.success(), "omni-cli {}: {text}", args.join(" "));
    Ok(text)
}

/// Check a built omni: its version, the interface it serves (`web`), the session cookie, a game added and browsed
/// through the API, a clean stop. Returns the version.
pub fn smoke(cli: &Path, web: bool) -> Result<String> {
    let home = tempfile::tempdir()?;
    install(home.path())?;
    let mut server = Running(
        Command::new(cli)
            .args(["ui", "--no-open", "--port", "8799"])
            .env("OMNI_HOME", home.path())
            .stdout(Stdio::null())
            .spawn()?,
    );
    let run_file = home.path().join("workspace").join("state").join("run.json");
    let port = wait("start", || {
        if let Some(end) = server.0.try_wait()? {
            bail!("omni-cli ui stopped: {end}");
        }
        let run = std::fs::read(&run_file)
            .ok()
            .and_then(|b| serde_json::from_slice::<Value>(&b).ok());
        Ok(run.and_then(|r| r["port"].as_u64()))
    })?;
    let agent = Agent::config_builder()
        .http_status_as_error(false)
        .proxy(None)
        .timeout_global(Some(Duration::from_secs(30)))
        .build()
        .new_agent();
    let mut api = Api {
        agent,
        base: format!("http://127.0.0.1:{port}"),
        cookie: String::new(),
    };

    let system = api.json("/api/system")?;
    let version = system["version"].as_str().context("no version")?.to_string();
    ensure!(
        api.ask("GET", "/api/jobs")?.0 == 403,
        "/api/jobs answers without the session cookie"
    );
    let page = api.agent.get(&format!("{}/", api.base)).call()?;
    let cookie = page
        .headers()
        .get("set-cookie")
        .context("the page sets no session cookie")?;
    api.cookie = cookie.to_str()?.split(';').next().unwrap_or_default().to_string();
    if web {
        let (status, page) = api.ask("GET", "/")?;
        let page = String::from_utf8_lossy(&page).to_lowercase();
        ensure!(
            status == 200 && page.contains("<html"),
            "the interface is not in the package"
        );
    }

    let sources = api.json("/api/sources")?;
    let listed = sources
        .as_array()
        .is_some_and(|s| s.iter().any(|x| x["id"] == "hitman3"));
    ensure!(listed, "the game is not listed: {sources}");
    let key = wait("catalog", || {
        let found = api.json("/api/hitman3/props?q=crate")?;
        Ok(found["items"][0]["key"].as_str().map(String::from))
    })?;
    let (status, glb) = api.ask("GET", &format!("/api/hitman3/props/{key}/glb"))?;
    ensure!(
        status == 200 && glb.starts_with(b"glTF"),
        "preview of the prop: status {status}"
    );

    let (status, _) = api.ask("POST", "/api/shutdown")?;
    ensure!(status == 200, "shutdown: status {status}");
    wait("stop", || Ok(server.0.try_wait()?))?;
    ensure!(!run_file.exists(), "run.json is left behind");
    Ok(version)
}

#[cfg(test)]
mod tests {
    #[test]
    fn the_names_are_those_of_the_game() {
        for h in [crate::PRIM, crate::MATI, crate::TEXT] {
            assert!(crate::NAMES.contains(&format!("{h:016X}")));
        }
    }
}
