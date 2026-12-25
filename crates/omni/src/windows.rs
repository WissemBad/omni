//! Windows integration: Steam libraries, folders opened in Explorer, directory junctions, native dialogs, the machine
//! load. Elsewhere (the tests run on Linux) each function answers as a PC without that feature.

use std::path::{Path, PathBuf};
use std::process::Command;
#[cfg(windows)]
use std::sync::OnceLock;

use anyhow::{bail, Result};

use crate::text::rx;
use crate::{config, files};

/// A child process without a console window.
pub fn quiet(cmd: &mut Command) -> &mut Command {
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        cmd.creation_flags(0x0800_0000); // CREATE_NO_WINDOW
    }
    cmd
}

rx!(rx_path, r#""path"\s+"([^"]+)""#);
rx!(rx_name, r#""name"\s+"([^"]*)""#);
rx!(rx_dir, r#""installdir"\s+"([^"]*)""#);

pub fn steam_root() -> Option<PathBuf> {
    #[cfg(windows)]
    {
        use windows_registry::{CURRENT_USER, LOCAL_MACHINE};
        for (hive, key, name) in [
            (CURRENT_USER, r"Software\Valve\Steam", "SteamPath"),
            (LOCAL_MACHINE, r"SOFTWARE\WOW6432Node\Valve\Steam", "InstallPath"),
        ] {
            if let Ok(v) = hive.open(key).and_then(|k| k.get_string(name)) {
                let p = PathBuf::from(v);
                if p.is_dir() {
                    return Some(p);
                }
            }
        }
    }
    let base = std::env::var_os("ProgramFiles(x86)")
        .map(PathBuf::from)
        .unwrap_or_else(|| PathBuf::from(r"C:\Program Files (x86)"));
    let p = base.join("Steam");
    p.is_dir().then_some(p)
}

/// Every Steam library folder (the Steam folder itself + those of `libraryfolders.vdf`).
pub fn steam_libraries() -> Vec<PathBuf> {
    let Some(root) = steam_root() else {
        return Vec::new();
    };
    let mut libs = vec![root.clone()];
    if let Ok(b) = std::fs::read(root.join("steamapps").join("libraryfolders.vdf")) {
        for m in rx_path().captures_iter(&String::from_utf8_lossy(&b)) {
            let p = PathBuf::from(m[1].replace(r"\\", r"\"));
            if p.is_dir() && !libs.contains(&p) {
                libs.push(p);
            }
        }
    }
    libs
}

/// (name, install folder name) of every Steam manifest of a `steamapps` folder.
pub fn steam_manifests(apps: &Path) -> Vec<(String, String)> {
    files::children(apps)
        .into_iter()
        .filter(|p| {
            let n = files::file_name(p);
            n.starts_with("appmanifest_") && n.ends_with(".acf")
        })
        .filter_map(|p| {
            let t = String::from_utf8_lossy(&std::fs::read(p).ok()?).into_owned();
            let dir = rx_dir().captures(&t)?[1].to_string();
            let name = rx_name().captures(&t).map(|m| m[1].to_string()).unwrap_or_default();
            Some((name, dir))
        })
        .collect()
}

/// The install folder of a Steam game by (part of) its manifest name or folder name (lower case).
pub fn find_steam_game(names: &[&str]) -> Option<PathBuf> {
    for lib in steam_libraries() {
        let apps = lib.join("steamapps");
        for (name, dir) in steam_manifests(&apps) {
            let hay = format!("{name} {dir}").to_lowercase();
            let path = apps.join("common").join(&dir);
            if names.iter().any(|n| hay.contains(n)) && path.is_dir() {
                return Some(path);
            }
        }
    }
    None
}

/// The user's Documents folder as Windows knows it (it may be redirected, e.g. to OneDrive).
pub fn documents_dir() -> PathBuf {
    #[cfg(windows)]
    {
        use windows::Win32::System::Com::CoTaskMemFree;
        use windows::Win32::UI::Shell::{FOLDERID_Documents, SHGetKnownFolderPath, KNOWN_FOLDER_FLAG};
        // SAFETY: the shell returns a string it allocated, read before it is freed.
        unsafe {
            if let Ok(p) = SHGetKnownFolderPath(&FOLDERID_Documents, KNOWN_FOLDER_FLAG(0), None) {
                let s = p.to_string();
                CoTaskMemFree(Some(p.0 as *const _));
                if let Ok(s) = s {
                    return PathBuf::from(s);
                }
            }
        }
    }
    config::user_dir().join("Documents")
}

/// Show a file (selected) or a folder in Explorer.
pub fn reveal(path: &Path) -> Result<()> {
    if !cfg!(windows) {
        bail!("l’Explorateur n’existe que sous Windows");
    }
    let mut c = Command::new("explorer");
    if path.is_file() {
        #[cfg(windows)]
        {
            use std::os::windows::process::CommandExt;
            c.raw_arg(format!("/select,\"{}\"", path.display()));
        }
    } else {
        c.arg(path);
    }
    c.spawn()?;
    Ok(())
}

/// Put an image file on the clipboard (as a picture, ready to paste in a chat). False when Windows refuses.
pub fn copy_image(path: &Path) -> bool {
    if !cfg!(windows) {
        return false;
    }
    // the path travels in the environment: no quoting to get wrong
    let script = "Add-Type -AssemblyName System.Windows.Forms,System.Drawing;\
                  $i=[System.Drawing.Image]::FromFile($env:WSM_OMNI_IMAGE);\
                  [System.Windows.Forms.Clipboard]::SetImage($i);$i.Dispose()";
    let mut c = Command::new("powershell");
    c.args(["-NoProfile", "-NonInteractive", "-STA", "-Command", script])
        .env("WSM_OMNI_IMAGE", path);
    quiet(&mut c).output().is_ok_and(|o| o.status.success())
}

pub fn is_link(p: &Path) -> bool {
    std::fs::read_link(p).is_ok()
}

/// Directory junction `link` -> `target` (a symbolic link outside Windows).
pub fn make_junction(link: &Path, target: &Path) -> Result<()> {
    if let Some(d) = link.parent() {
        std::fs::create_dir_all(d)?;
    }
    #[cfg(windows)]
    {
        use std::os::windows::process::CommandExt;
        let mut c = Command::new("cmd");
        c.raw_arg(format!("/c mklink /J \"{}\" \"{}\"", link.display(), target.display()));
        let o = quiet(&mut c).output()?;
        if !o.status.success() {
            bail!("{}", String::from_utf8_lossy(&[o.stdout, o.stderr].concat()).trim());
        }
        Ok(())
    }
    #[cfg(unix)]
    {
        std::os::unix::fs::symlink(target, link)?;
        Ok(())
    }
}

/// Removes the junction only, never the target's content.
pub fn remove_junction(link: &Path) -> std::io::Result<()> {
    if cfg!(windows) {
        std::fs::remove_dir(link)
    } else {
        std::fs::remove_file(link)
    }
}

/// Garry's Mod locks the files of its addons: a conversion or a move fails while it is open.
pub fn gmod_running() -> bool {
    if !cfg!(windows) {
        return false;
    }
    let mut c = Command::new("tasklist");
    c.args(["/FO", "CSV", "/NH"]);
    quiet(&mut c).output().is_ok_and(|o| {
        let all = String::from_utf8_lossy(&o.stdout).to_lowercase();
        ["\"gmod.exe\"", "\"hl2.exe\""].iter().any(|p| all.contains(p))
    })
}

/// Open an address with the program Windows has for it (`steam://...`).
pub fn open_url(url: &str) -> Result<()> {
    #[cfg(windows)]
    {
        use windows::core::{w, HSTRING};
        use windows::Win32::UI::Shell::ShellExecuteW;
        use windows::Win32::UI::WindowsAndMessaging::SW_SHOWNORMAL;
        // SAFETY: plain call; the strings outlive it.
        let r = unsafe { ShellExecuteW(None, w!("open"), &HSTRING::from(url), None, None, SW_SHOWNORMAL) };
        if r.0 as usize <= 32 {
            bail!("Windows n’a pas pu ouvrir {url}");
        }
        Ok(())
    }
    #[cfg(not(windows))]
    bail!("{url} ne s’ouvre que sous Windows")
}

/// Window the native dialogs belong to: they open in front of it, and block it.
#[cfg(windows)]
static OWNER: std::sync::atomic::AtomicIsize = std::sync::atomic::AtomicIsize::new(0);

#[cfg(windows)]
pub fn set_dialog_owner(hwnd: isize) {
    OWNER.store(hwnd, std::sync::atomic::Ordering::Relaxed);
}

#[cfg(windows)]
struct Owner(std::num::NonZeroIsize);

#[cfg(windows)]
impl raw_window_handle::HasWindowHandle for Owner {
    fn window_handle(&self) -> Result<raw_window_handle::WindowHandle<'_>, raw_window_handle::HandleError> {
        let h = raw_window_handle::Win32WindowHandle::new(self.0);
        // SAFETY: the main window lives as long as the process.
        Ok(unsafe { raw_window_handle::WindowHandle::borrow_raw(h.into()) })
    }
}

#[cfg(windows)]
impl raw_window_handle::HasDisplayHandle for Owner {
    fn display_handle(&self) -> Result<raw_window_handle::DisplayHandle<'_>, raw_window_handle::HandleError> {
        Ok(raw_window_handle::DisplayHandle::windows())
    }
}

#[cfg(windows)]
fn dialog(title: &str) -> rfd::FileDialog {
    let d = rfd::FileDialog::new().set_title(title);
    let owner = std::num::NonZeroIsize::new(OWNER.load(std::sync::atomic::Ordering::Relaxed));
    match owner {
        Some(h) => d.set_parent(&Owner(h)),
        None => d,
    }
}

/// A message box, for what happens before there is a window.
#[cfg(windows)]
pub fn warn(text: &str) {
    message(text, rfd::MessageButtons::Ok);
}

/// A question; true for yes.
#[cfg(windows)]
pub fn confirm(text: &str) -> bool {
    message(text, rfd::MessageButtons::YesNo) == rfd::MessageDialogResult::Yes
}

#[cfg(windows)]
fn message(text: &str, buttons: rfd::MessageButtons) -> rfd::MessageDialogResult {
    let d = rfd::MessageDialog::new().set_title("omni").set_description(text);
    d.set_level(rfd::MessageLevel::Warning).set_buttons(buttons).show()
}

/// Native "select folder" dialog; an empty string when it is cancelled.
pub fn pick_folder(title: &str) -> Result<String> {
    #[cfg(windows)]
    {
        let p = dialog(title).pick_folder();
        Ok(p.map(|p| p.display().to_string()).unwrap_or_default())
    }
    #[cfg(not(windows))]
    {
        let _ = title;
        bail!("la fenêtre de choix n’existe que sous Windows")
    }
}

/// Native "open file" dialog limited to `extensions` (without the dot), named `name` in its type list.
pub fn pick_file(title: &str, name: &str, extensions: &[&str]) -> Result<String> {
    #[cfg(windows)]
    {
        let p = dialog(title).add_filter(name, extensions).pick_file();
        Ok(p.map(|p| p.display().to_string()).unwrap_or_default())
    }
    #[cfg(not(windows))]
    {
        let _ = (title, name, extensions);
        bail!("la fenêtre de choix n’existe que sous Windows")
    }
}

/// Tie a process to this one: it dies with omni, even when omni is killed (a crash used to leave studiomdl running,
/// sometimes for ever on a hull it cannot build). The others that omni starts, like the installer of an update, live on.
pub fn die_with_us(child: &std::process::Child) {
    #[cfg(windows)]
    {
        use std::os::windows::io::AsRawHandle;
        use windows::Win32::Foundation::HANDLE;
        use windows::Win32::System::JobObjects::*;
        // the job closes, and kills its processes, with the last handle to it: the one kept here for the life of omni
        static JOB: OnceLock<Option<usize>> = OnceLock::new();
        let job = JOB.get_or_init(|| {
            let mut info = JOBOBJECT_EXTENDED_LIMIT_INFORMATION::default();
            info.BasicLimitInformation.LimitFlags = JOB_OBJECT_LIMIT_KILL_ON_JOB_CLOSE;
            // SAFETY: plain Win32 calls on a handle created here; `info` outlives the call that reads it.
            unsafe {
                let job = CreateJobObjectW(None, None).ok()?;
                let size = std::mem::size_of_val(&info) as u32;
                SetInformationJobObject(
                    job,
                    JobObjectExtendedLimitInformation,
                    &info as *const _ as *const _,
                    size,
                )
                .ok()?;
                Some(job.0 as usize)
            }
        });
        if let Some(job) = job {
            // SAFETY: both handles are open: the job is never closed, and `child` owns the other one.
            let tied = unsafe { AssignProcessToJobObject(HANDLE(*job as *mut _), HANDLE(child.as_raw_handle())) };
            if let Err(e) = tied {
                log::debug!("job object: {e}");
            }
        }
    }
    #[cfg(not(windows))]
    let _ = child;
}

/// Free bytes of the disk that holds `path` (or its closest existing parent).
pub fn free_bytes(path: &Path) -> u64 {
    let Some(p) = path.ancestors().find(|p| p.exists()) else {
        return 0;
    };
    #[cfg(windows)]
    {
        use windows::core::HSTRING;
        use windows::Win32::Storage::FileSystem::GetDiskFreeSpaceExW;
        let mut free = 0u64;
        // SAFETY: `free` outlives the call, the other outputs are optional.
        unsafe {
            let _ = GetDiskFreeSpaceExW(&HSTRING::from(p.as_os_str()), Some(&mut free), None, None);
        }
        free
    }
    #[cfg(not(windows))]
    {
        let o = Command::new("df").args(["-PB1"]).arg(p).output();
        o.ok()
            .and_then(|o| {
                let t = String::from_utf8_lossy(&o.stdout).into_owned();
                t.lines().nth(1)?.split_whitespace().nth(3)?.parse().ok()
            })
            .unwrap_or(0)
    }
}
