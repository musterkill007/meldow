//! Native menus share the UI's explicit language choice.
use oink_agent::config::UiLanguage;
use tauri::AppHandle;
#[cfg(target_os = "macos")]
use tauri::Manager;

#[cfg(any(target_os = "macos", test))]
#[derive(serde::Deserialize)]
struct MenuLabels {
    about: String,
    open: String,
    quit: String,
    edit: String,
    undo: String,
    redo: String,
    cut: String,
    copy: String,
    paste: String,
    select_all: String,
    window: String,
    minimize: String,
    exit_full_screen: String,
    close_window: String,
    stop_display: String,
    send_back: String,
}

#[cfg(any(target_os = "macos", test))]
#[derive(serde::Deserialize)]
#[serde(deny_unknown_fields)]
struct MenuCatalog {
    en: MenuLabels,
    #[serde(rename = "zh-Hans")]
    zh_hans: MenuLabels,
}

#[cfg(any(target_os = "macos", test))]
fn catalog() -> &'static MenuCatalog {
    static CATALOG: std::sync::OnceLock<MenuCatalog> = std::sync::OnceLock::new();
    CATALOG.get_or_init(|| {
        serde_json::from_str(include_str!("../locales/native-menu.json")).expect("complete native menu catalogue")
    })
}

#[cfg(any(target_os = "macos", test))]
fn labels(language: UiLanguage) -> &'static MenuLabels {
    let catalog = catalog();
    match language {
        UiLanguage::Auto => labels(crate::system_locale::auto_language()),
        UiLanguage::SimplifiedChinese => &catalog.zh_hans,
        UiLanguage::English => &catalog.en,
    }
}

#[tauri::command]
pub fn shell_set_language(app: AppHandle, language: UiLanguage) {
    crate::app::on_main(&app, move |app| {
        if let Err(error) = install(app, language) {
            tracing::error!(%error, "native menu language update failed");
        }
    });
}

#[cfg(target_os = "macos")]
const EXIT_FULL_SCREEN: &str = "shell-exit-full-screen";

/// Whether the window that has the keyboard is in full screen.
#[cfg(target_os = "macos")]
fn full_screen() -> bool {
    use objc2_app_kit::{NSApplication, NSWindowStyleMask};
    objc2::MainThreadMarker::new()
        .and_then(|mtm| NSApplication::sharedApplication(mtm).keyWindow())
        .is_some_and(|window| window.styleMask().contains(NSWindowStyleMask::FullScreen))
}

/// To be called when that has changed.
#[cfg(target_os = "macos")]
pub(crate) fn full_screen_changed(app: &AppHandle) {
    let menus = app.menu().and_then(|menu| menu.items().ok()).unwrap_or_default();
    let entry = menus.iter().find_map(|menu| menu.as_submenu()?.get(EXIT_FULL_SCREEN));
    if let Some(entry) = entry.as_ref().and_then(|entry| entry.as_menuitem()) {
        let _ = entry.set_enabled(full_screen());
    }
}

#[cfg(target_os = "macos")]
pub fn install(app: &AppHandle, language: UiLanguage) -> tauri::Result<()> {
    use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
    let labels = labels(language);
    let about = MenuItem::with_id(app, "shell-about", &labels.about, true, None::<&str>)?;
    let open = MenuItem::with_id(app, "shell-main", &labels.open, true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "shell-quit", &labels.quit, true, Some("CmdOrCtrl+Q"))?;
    let separator = PredefinedMenuItem::separator(app)?;
    // A process beside the interface ends what it shows when it quits, not Meldow.
    let viewer = crate::viewer::own_process(app);
    let product = if viewer {
        let label = if crate::viewer::display_process(app) {
            &labels.stop_display
        } else {
            &labels.send_back
        };
        let end = MenuItem::with_id(app, "shell-end-viewer", label, true, Some("CmdOrCtrl+Q"))?;
        Submenu::with_items(app, "Meldow", true, &[&open, &separator, &end])?
    } else {
        Submenu::with_items(app, "Meldow", true, &[&about, &open, &separator, &quit])?
    };
    let edit = Submenu::with_items(
        app,
        &labels.edit,
        true,
        &[
            &PredefinedMenuItem::undo(app, Some(&labels.undo))?,
            &PredefinedMenuItem::redo(app, Some(&labels.redo))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, Some(&labels.cut))?,
            &PredefinedMenuItem::copy(app, Some(&labels.copy))?,
            &PredefinedMenuItem::paste(app, Some(&labels.paste))?,
            &PredefinedMenuItem::select_all(app, Some(&labels.select_all))?,
        ],
    )?;
    // The main window is borderless (custom title bar), so AppKit's predefined
    // performClose:/performMiniaturize: items have no native buttons to act on.
    // These items act on the focused Tauri window directly (see window_command).
    let window = Submenu::with_items(
        app,
        &labels.window,
        true,
        &[
            &MenuItem::with_id(app, "shell-minimize", &labels.minimize, true, Some("CmdOrCtrl+M"))?,
            &MenuItem::with_id(
                app,
                "shell-close-window",
                &labels.close_window,
                true,
                Some("CmdOrCtrl+W"),
            )?,
        ],
    )?;
    let menu = if viewer {
        // A viewer in full screen has no title bar that leads out of it.
        let exit = MenuItem::with_id(
            app,
            EXIT_FULL_SCREEN,
            &labels.exit_full_screen,
            full_screen(),
            None::<&str>,
        )?;
        window.insert(&exit, 1)?;
        Menu::with_items(app, &[&product, &window])?
    } else {
        Menu::with_items(app, &[&product, &edit, &window])?
    };
    app.set_menu(menu)?;
    Ok(())
}

#[cfg(target_os = "macos")]
pub(crate) fn window_command(app: &AppHandle, id: &str) {
    let mut windows = app.webview_windows().into_values();
    let Some(window) = windows.find(|window| window.is_focused().unwrap_or(false)) else {
        return;
    };
    match id {
        "shell-close-window" => {
            let _ = window.close();
        }
        "shell-minimize" => crate::viewer::macos::minimize(app, &window),
        EXIT_FULL_SCREEN => {
            let _ = window.set_fullscreen(false);
        }
        _ => {}
    }
}

#[cfg(not(target_os = "macos"))]
pub fn install(_app: &AppHandle, _language: UiLanguage) -> tauri::Result<()> {
    Ok(())
}

#[cfg(test)]
mod tests {
    use oink_agent::config::UiLanguage;

    #[test]
    fn about_menu_uses_the_product_name_in_every_language() {
        assert_eq!(super::labels(UiLanguage::English).about, "About Meldow");
        assert_eq!(super::labels(UiLanguage::SimplifiedChinese).about, "关于 Meldow");
    }

    #[test]
    fn native_menu_catalog_contains_every_complete_language() {
        let catalog = super::catalog();
        for labels in [&catalog.en, &catalog.zh_hans] {
            for label in [&labels.about, &labels.open, &labels.quit] {
                assert!(label.contains("Meldow"), "missing product name in {label:?}");
            }
            assert!(!labels.quit.ends_with('…'), "native Quit has no follow-up dialog");
            for label in [
                &labels.about,
                &labels.open,
                &labels.quit,
                &labels.edit,
                &labels.undo,
                &labels.redo,
                &labels.cut,
                &labels.copy,
                &labels.window,
                &labels.minimize,
                &labels.exit_full_screen,
                &labels.close_window,
                &labels.stop_display,
                &labels.send_back,
                &labels.paste,
                &labels.select_all,
            ] {
                assert!(!label.trim().is_empty());
            }
        }
    }
}
