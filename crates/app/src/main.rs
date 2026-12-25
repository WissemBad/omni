//! omni as a desktop application: the interface in a native window (Edge WebView2), served by this same process.
//!
//! * One instance: a second launch brings the window of the first one to the front.
//! * The window opens at once on a waiting page; the server starts behind it.
//! * Size, position and maximised state are remembered.
//! * A `.mdl`, a `.gma` or a folder given on the command line (double-click) or dropped on the window opens in the viewer.
//! * Closing the window while a job runs keeps omni working in the notification area; a notification tells when the job
//!   is done. Closing it with nothing running quits.
#![cfg_attr(windows, windows_subsystem = "windows")]

#[cfg(any(windows, test))]
mod place;
#[cfg(windows)]
mod toast;
#[cfg(windows)]
mod window;

#[cfg(windows)]
fn main() {
    window::run();
}

#[cfg(not(windows))]
fn main() {
    eprintln!("la fenêtre d'omni n'existe que sous Windows : utilise « omni-cli ui »");
    std::process::exit(1);
}
