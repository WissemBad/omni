//! The window, the notification-area icon and what links them to the local server.

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::OnceLock;

use anyhow::{Context, Result};
use omni::instance::{self, Server, PORT};
use omni::{config, files, logs, server, windows as system};
use serde_json::{json, Value};
use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, TrayIconBuilder, TrayIconEvent};
use tauri::webview::NewWindowResponse;
use tauri::{
    AppHandle, DragDropEvent, LogicalPosition, LogicalSize, Manager, Monitor, PhysicalPosition, RunEvent, Url,
    WebviewUrl, WebviewWindow, WebviewWindowBuilder, WindowEvent,
};
use windows::core::w;
use windows::Win32::Foundation::{GetLastError, ERROR_ALREADY_EXISTS};
use windows::Win32::System::Threading::CreateMutexW;

use crate::place::{Place, Screen, MIN};
use crate::toast;

const MAIN: &str = "main";
const TRAY: &str = "omni";
/// A job shorter than this is not worth a notification.
const LONG_JOB: f64 = 15.0;
const NO_WEBVIEW: &str =
    "omni utilise Microsoft Edge WebView2 pour sa fenêtre, mais il n’est pas disponible sur ce PC.\n\n\
    Installe-le (microsoft.com/edge/webview2) ; en attendant, omni s’ouvre dans ton navigateur.";

/// State of the window: the address of the interface, and the server when this process is the one that runs it.
#[derive(Default)]
struct Desk {
    url: OnceLock<String>,
    server: OnceLock<Server>,
    quitting: AtomicBool,
}

pub fn run() {
    instance::begin(false);
    let page = instance::asked_page(&std::env::args().skip(1).collect::<Vec<_>>());
    if !first_instance() {
        instance::focus(&page);
        return;
    }
    toast::register();
    let shown = match tauri::webview_version() {
        Ok(_) => window(page.clone()),
        Err(e) => Err(e.into()),
    };
    if let Err(e) = shown {
        log::error!("window: {e:#}");
        system::warn(NO_WEBVIEW);
        if let Err(e) = browser(&page) {
            log::error!("server: {e:#}");
            system::warn(&format!("omni n’a pas pu démarrer : {e:#}"));
        }
    }
}

/// False when another omni window already owns the name. The handle stays open as long as the process.
fn first_instance() -> bool {
    // SAFETY: plain calls; the error is read before anything else can replace it.
    unsafe {
        let made = CreateMutexW(None, false, w!("Local\\omni-desktop-app"));
        !(made.is_ok() && GetLastError() == ERROR_ALREADY_EXISTS)
    }
}

/// Without a web view: the interface in the default browser, until it asks omni to stop.
fn browser(page: &str) -> Result<()> {
    if let Some(url) = instance::running(PORT) {
        return system::open_url(&(url + page));
    }
    let server = Server::start(PORT)?;
    system::open_url(&format!("{}{page}", server.url))?;
    server.wait();
    Ok(())
}

fn window(page: String) -> Result<()> {
    let app = tauri::Builder::default()
        .manage(Desk::default())
        .setup(move |app| {
            open(app.handle())?;
            let handle = app.handle().clone();
            std::thread::spawn(move || {
                if let Err(e) = logs::guarded("démarrage", || boot(&handle, &page)) {
                    log::error!("startup: {e:#}");
                    let log = logs::setup(false).display().to_string();
                    call(&handle, "failed", &[json!(format!("{e:#}")), json!(log)]);
                }
            });
            Ok(())
        })
        .build(tauri::generate_context!())?;
    app.run(|app, event| match event {
        RunEvent::WindowEvent { event, .. } => on_window(app, event),
        RunEvent::Exit => {
            if let Some(s) = app.state::<Desk>().server.get() {
                s.stop();
            }
        }
        _ => {}
    });
    Ok(())
}

fn open(app: &AppHandle) -> Result<()> {
    let here = app.clone();
    let screens = screens(app);
    let saved: Option<Place> = files::read_json(&place_file()).and_then(|v| serde_json::from_value(v).ok());
    let place = saved.unwrap_or_default().fitted(&screens);
    let profile = config::get().workspace.join("webview");
    std::fs::create_dir_all(&profile)?;
    let mut window = WebviewWindowBuilder::new(app, MAIN, WebviewUrl::App("index.html".into()))
        .title("omni")
        .inner_size(place.width, place.height)
        .min_inner_size(MIN.0, MIN.1)
        .background_color(tauri::window::Color(11, 11, 16, 255))
        .data_directory(profile)
        .zoom_hotkeys_enabled(true)
        .maximized(place.maximized)
        .on_navigation(move |url| {
            let inside = is_ours(url) || !matches!(url.scheme(), "http" | "https");
            if !inside {
                outside(url);
            }
            inside
        })
        .on_new_window(move |url, _| {
            // a file of omni is downloaded by this window, which holds the session; the rest is for the browser
            match main_window(&here) {
                Some(w) if is_ours(&url) => {
                    let _ = w.navigate(url);
                }
                _ => outside(&url),
            }
            NewWindowResponse::Deny
        });
    window = match (place.x, place.y) {
        (Some(x), Some(y)) => window.position(x, y),
        _ => window.center(),
    };
    let window = window.build()?;
    if let Ok(h) = window.hwnd() {
        system::set_dialog_owner(h.0 as isize);
    }
    Ok(())
}

/// The interface, or the waiting page.
fn is_ours(url: &Url) -> bool {
    matches!(url.host_str(), Some("127.0.0.1" | "tauri.localhost"))
}

fn outside(url: &Url) {
    if url.scheme() == "https" {
        if let Err(e) = system::open_url(url.as_str()) {
            log::warn!("{e:#}");
        }
    }
}

/// Behind the waiting page: start the server, then show the interface.
fn boot(app: &AppHandle, page: &str) -> Result<()> {
    let desk = app.state::<Desk>();
    let url = match instance::running(PORT) {
        Some(url) => url, // started from the command line
        None => {
            let server = Server::start(PORT)?;
            server.app.attach(Box::new(Shell(app.clone())));
            let url = server.url.clone();
            let _ = desk.server.set(server);
            url
        }
    };
    let _ = desk.url.set(url);
    go(app, page)
}

fn main_window(app: &AppHandle) -> Option<WebviewWindow> {
    app.get_webview_window(MAIN)
}

/// Show a page of the interface.
fn go(app: &AppHandle, page: &str) -> Result<()> {
    let base = app.state::<Desk>().url.get().context("omni démarre encore")?.clone();
    let window = main_window(app).context("pas de fenêtre")?;
    Ok(window.navigate(Url::parse(&(base + page))?)?)
}

/// Call a function of the page, with JSON values.
fn call(app: &AppHandle, function: &str, args: &[Value]) {
    let args: Vec<String> = args.iter().map(Value::to_string).collect();
    if let Some(w) = main_window(app) {
        let _ = w.eval(format!("{function}({})", args.join(",")));
    }
}

/// Tell the interface that something happened outside the page (`omni:drag`: files are held over the window).
fn tell(app: &AppHandle, event: &str, detail: Value) {
    let options = json!({ "detail": detail });
    if let Some(w) = main_window(app) {
        let _ = w.eval(format!("dispatchEvent(new CustomEvent({}, {options}))", json!(event)));
    }
}

/// Bring the window to the front.
fn show(app: &AppHandle) {
    if let Some(w) = main_window(app) {
        let _ = w.show();
        let _ = w.unminimize();
        let _ = w.set_focus();
    }
    if let Some(t) = app.tray_by_id(TRAY) {
        let _ = t.set_visible(false);
    }
}

fn on_window(app: &AppHandle, event: WindowEvent) {
    match event {
        WindowEvent::CloseRequested { api, .. } => {
            if !closing(app) {
                api.prevent_close();
            }
        }
        WindowEvent::DragDrop(DragDropEvent::Enter { paths, .. }) => {
            tell(
                app,
                "omni:drag",
                json!({"over": true, "ok": first_openable(&paths).is_some()}),
            );
        }
        WindowEvent::DragDrop(DragDropEvent::Leave) => tell(app, "omni:drag", json!({"over": false})),
        WindowEvent::DragDrop(DragDropEvent::Drop { paths, .. }) => {
            tell(app, "omni:drag", json!({"over": false}));
            if let Some(p) = first_openable(&paths) {
                if let Err(e) = go(app, &instance::view_page(&p)) {
                    log::warn!("drop: {e:#}");
                }
            }
        }
        _ => {}
    }
}

fn first_openable(paths: &[PathBuf]) -> Option<PathBuf> {
    let known = |p: &&PathBuf| instance::openable(&p.display().to_string());
    paths.iter().find(known).cloned()
}

/// Whether the window may close: with a job running it is only hidden, and omni finishes in the background.
fn closing(app: &AppHandle) -> bool {
    let desk = app.state::<Desk>();
    if desk.quitting.load(Ordering::Relaxed) {
        return true;
    }
    if let Err(e) = remember(app) {
        log::debug!("window.json: {e:#}");
    }
    let jobs = desk.server.get().map_or(0, |s| s.app.jobs.live("", "").len());
    if jobs == 0 {
        return true;
    }
    if let Err(e) = tray(app) {
        log::warn!("tray icon: {e:#}");
        return system::confirm(&format!(
            "{jobs} travail(aux) en cours seront interrompus.\n\nFermer omni quand même ?"
        ));
    }
    if let Some(w) = main_window(app) {
        let _ = w.hide();
    }
    let text = format!("{jobs} travail(aux) en cours. Clique sur l’icône pour rouvrir omni.");
    notify(app, "omni continue en arrière-plan", &text);
    false
}

fn notify(app: &AppHandle, title: &str, text: &str) {
    let app = app.clone();
    toast::show(title, text, move || show(&app));
}

fn quit(app: &AppHandle) {
    app.state::<Desk>().quitting.store(true, Ordering::Relaxed);
    app.exit(0);
}

/// The icon near the clock, while the window is hidden.
fn tray(app: &AppHandle) -> Result<()> {
    if let Some(t) = app.tray_by_id(TRAY) {
        return Ok(t.set_visible(true)?);
    }
    let menu = Menu::with_items(
        app,
        &[
            &MenuItem::with_id(app, "open", "Ouvrir omni", true, None::<&str>)?,
            &MenuItem::with_id(app, "quit", "Quitter", true, None::<&str>)?,
        ],
    )?;
    let icon = app.default_window_icon().context("no icon")?.clone();
    TrayIconBuilder::with_id(TRAY)
        .icon(icon)
        .tooltip("omni")
        .menu(&menu)
        .show_menu_on_left_click(false)
        .on_menu_event(|app, e| match e.id().as_ref() {
            "quit" => quit(app),
            _ => show(app),
        })
        .on_tray_icon_event(|tray, e| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                ..
            } = e
            {
                show(tray.app_handle());
            }
        })
        .build(app)?;
    Ok(())
}

// ---- size and position ---------------------------------------------------------------------------------------
fn place_file() -> PathBuf {
    config::get().config_dir().join("window.json")
}

fn screens(app: &AppHandle) -> Vec<Screen> {
    let logical = |m: &Monitor| {
        let (at, size): (LogicalPosition<f64>, LogicalSize<f64>) = (
            m.position().to_logical(m.scale_factor()),
            m.size().to_logical(m.scale_factor()),
        );
        Screen {
            x: at.x,
            y: at.y,
            width: size.width,
            height: size.height,
        }
    };
    let main = app.primary_monitor().ok().flatten();
    let all = app.available_monitors().unwrap_or_default();
    main.iter().chain(&all).map(logical).collect()
}

fn remember(app: &AppHandle) -> Result<()> {
    let window = main_window(app).context("no window")?;
    let file = place_file();
    let mut place: Place = files::read_json(&file)
        .and_then(|v| serde_json::from_value(v).ok())
        .unwrap_or_default();
    place.maximized = window.is_maximized()?;
    // the normal size is kept for when the window is no longer maximised
    if !place.maximized && !window.is_minimized()? {
        let scale = window.scale_factor()?;
        let at: LogicalPosition<f64> = PhysicalPosition::to_logical(&window.outer_position()?, scale);
        let size: LogicalSize<f64> = window.inner_size()?.to_logical(scale);
        (place.x, place.y) = (Some(at.x), Some(at.y));
        (place.width, place.height) = (size.width, size.height);
    }
    files::write_json(&file, &place)?;
    Ok(())
}

// ---- what the server asks of the window ------------------------------------------------------------------------
struct Shell(AppHandle);

impl server::Window for Shell {
    fn show(&self, page: &str) {
        show(&self.0);
        if !page.is_empty() {
            if let Err(e) = go(&self.0, page) {
                log::warn!("focus: {e:#}");
            }
        }
    }

    /// Told when the job was long and the user is elsewhere.
    fn job_finished(&self, job: &Value) {
        let time = |k: &str| job[k].as_f64().unwrap_or(0.0);
        let in_front = main_window(&self.0).is_some_and(|w| w.is_focused().unwrap_or(false));
        if in_front || time("ended") - time("started") < LONG_JOB {
            return;
        }
        let end = match job["phase"].as_str() {
            Some("done") => "terminé",
            Some("interrupted") => "interrompu",
            Some("cancelled") => "annulé",
            _ => "en échec",
        };
        let label = job["label"].as_str().unwrap_or("Travail");
        let text = match job["counts"]["FAILED"].as_u64() {
            Some(n) if n > 0 => format!("{n} échec(s). Ouvre omni pour le détail."),
            _ => "Ouvre omni pour voir le résultat.".into(),
        };
        notify(&self.0, &format!("{label} : {end}"), &text);
    }

    fn quit(&self) {
        quit(&self.0);
    }
}
