//! Windows notifications.

use tauri_winrt_notification::Toast;
use windows::core::HSTRING;
use windows::Win32::UI::Shell::SetCurrentProcessExplicitAppUserModelID;
use windows_registry::CURRENT_USER;

/// Name of omni for the taskbar and the notifications; the installer gives the same one to the shortcuts.
const ID: &str = "WissemIndustries.Omni";

/// Tell Windows who sends the notifications (the portable version has no shortcut that does).
pub fn register() {
    // SAFETY: plain call; the string outlives it.
    let _ = unsafe { SetCurrentProcessExplicitAppUserModelID(&HSTRING::from(ID)) };
    let named = CURRENT_USER
        .create(format!(r"Software\Classes\AppUserModelId\{ID}"))
        .and_then(|k| k.set_string("DisplayName", "Omni"));
    if let Err(e) = named {
        log::warn!("notifications: {e}");
    }
}

/// `clicked` runs when the user clicks the notification.
pub fn show(title: &str, text: &str, clicked: impl Fn() + Send + 'static) {
    let toast = Toast::new(ID).title(title).text1(text).on_activated(move |_| {
        clicked();
        Ok(())
    });
    if let Err(e) = toast.show() {
        log::warn!("notification: {e}");
    }
}
