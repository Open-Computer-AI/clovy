//! Unread totals on the menu bar item and the Dock icon, and system
//! notifications for new replies. Clicking a notification opens Clovy on
//! the chat it came from.

use std::sync::Once;

use tauri::{AppHandle, Emitter, Manager};

use crate::tray;

/// The event the window listens for to open a chat from a notification.
pub const OPEN_AGENT_EVENT: &str = "clovy://open-agent";

/// What the menu bar item shows next to its icon: nothing at zero, and a
/// capped figure so a large backlog doesn't widen the menu bar.
pub fn tray_label(count: u32) -> Option<String> {
    match count {
        0 => None,
        1..=99 => Some(count.to_string()),
        _ => Some("99+".into()),
    }
}

#[tauri::command]
pub fn set_unread_count(app: AppHandle, count: u32) {
    if let Some(tray) = app.tray_by_id(tray::ID) {
        let _ = tray.set_title(tray_label(count));
    }
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.set_badge_count((count > 0).then_some(i64::from(count)));
    }
}

#[tauri::command]
pub fn notify_reply(app: AppHandle, agent: String, title: String, body: String) {
    // Waiting for the click blocks, so each notification gets its own thread.
    // The thread ends when the notification is clicked or dismissed.
    std::thread::spawn(move || {
        if !deliver(&app, &title, &body) {
            return;
        }
        tray::show_main(&app);
        let _ = app.emit(OPEN_AGENT_EVENT, agent);
    });
}

#[cfg(target_os = "macos")]
fn deliver(app: &AppHandle, title: &str, body: &str) -> bool {
    use mac_notification_sys::{Notification, NotificationResponse};

    static SENDER: Once = Once::new();
    let bundle = app.config().identifier.clone();
    SENDER.call_once(|| {
        let _ = mac_notification_sys::set_application(&bundle);
    });
    matches!(
        Notification::new()
            .title(title)
            .message(body)
            .wait_for_click(true)
            .send(),
        Ok(NotificationResponse::Click)
    )
}

#[cfg(not(target_os = "macos"))]
fn deliver(_app: &AppHandle, _title: &str, _body: &str) -> bool {
    false
}

#[cfg(test)]
mod tests {
    use super::tray_label;

    #[test]
    fn the_menu_bar_shows_no_figure_at_zero_and_caps_large_ones() {
        assert_eq!(tray_label(0), None);
        assert_eq!(tray_label(7).as_deref(), Some("7"));
        assert_eq!(tray_label(99).as_deref(), Some("99"));
        assert_eq!(tray_label(250).as_deref(), Some("99+"));
    }
}
