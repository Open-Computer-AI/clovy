//! Clovy's menu bar item. Closing the window only hides it, so Clovy (and the
//! agents it keeps in sync) stays running; this item brings it back or quits.

use tauri::menu::{Menu, MenuItem, PredefinedMenuItem};
use tauri::tray::TrayIconBuilder;
use tauri::{AppHandle, Manager};

/// The Clovy mark as a macOS template image (44 x 44 RGBA pixels, decoded from
/// the original app's tray-icon-template.png so no image decoder is needed):
/// macOS tints it for the menu bar.
const ICON: &[u8] = include_bytes!("../icons/tray-icon-template.rgba");
const ICON_SIZE: u32 = 44;
const OPEN_ITEM: &str = "clovy-tray-open";
pub const QUIT_ITEM: &str = "clovy-tray-quit";
pub const ID: &str = "clovy";

pub fn install(app: &AppHandle) -> tauri::Result<()> {
    let name = app.package_info().name.clone();
    let menu = Menu::with_items(
        app,
        &[
            &MenuItem::with_id(app, OPEN_ITEM, format!("Open {name}"), true, None::<&str>)?,
            &PredefinedMenuItem::separator(app)?,
            &MenuItem::with_id(app, QUIT_ITEM, format!("Quit {name}"), true, None::<&str>)?,
        ],
    )?;
    let mut tray = TrayIconBuilder::with_id(ID)
        .tooltip(&name)
        .menu(&menu)
        .show_menu_on_left_click(true)
        .on_menu_event(|app, event| {
            if event.id() == OPEN_ITEM {
                show_main(app);
            }
        });
    let icon = tauri::image::Image::new(ICON, ICON_SIZE, ICON_SIZE);
    tray = tray.icon(icon).icon_as_template(true);
    tray.build(app)?;
    Ok(())
}

pub fn show_main(app: &AppHandle) {
    if let Some(main) = app.get_webview_window("main") {
        let _ = main.unminimize();
        let _ = main.show();
        let _ = main.set_focus();
    }
}

#[cfg(test)]
mod tests {
    use super::{ICON, ICON_SIZE};

    #[test]
    fn the_menu_bar_icon_is_whole_rgba_pixels() {
        assert_eq!(ICON.len(), (ICON_SIZE * ICON_SIZE * 4) as usize);
        // A template icon is drawn by its alpha; an all-clear one would vanish.
        assert!(ICON.chunks(4).any(|pixel| pixel[3] > 0));
    }
}
