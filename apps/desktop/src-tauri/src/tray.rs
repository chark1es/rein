//! The tray icon and the window's close behaviour.
//!
//! Closing the window never quits rein: the daemon and every running turn
//! stay alive. With "Keep running in tray" on (and a tray icon created), the
//! close button hides the window to the tray. Otherwise it minimizes the
//! window on Windows and Linux, and hides it to the Dock on macOS
//! (`lifecycle::close_target`). Quitting is its own action: the tray menu's
//! Quit, the macOS app menu, Cmd/Ctrl+Q and Settings' Quit button.

use tauri::menu::{Menu, MenuItem};
use tauri::tray::{MouseButton, MouseButtonState, TrayIconBuilder, TrayIconEvent};
use tauri::{AppHandle, Manager, WindowEvent};

use crate::lifecycle::{CloseAction, Quitting};
use crate::settings::{self, ShellSettingsState, TrayAvailability};

/// What a dock click or second launch asks the shell to do.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub enum Reveal {
    /// Show the main window, restore it and focus it.
    ShowAndFocus,
}

/// The action for a reopen request.
///
/// macOS can report a visible window that is merely behind another app, and a
/// tray-only app has no other way back, so both answers reveal the window.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn reopen_action(_has_visible_windows: bool) -> Reveal {
    Reveal::ShowAndFocus
}

/// Brings the main window back from the tray: Open rein, a tray click, a
/// second launch, a dock click.
///
/// Not while a quit is stopping the daemon: the quit hid the window, and
/// showing it again would only have it vanish when the stop ends.
pub fn show_main(app: &AppHandle) {
    if app.state::<Quitting>().is_quitting() {
        return;
    }
    if let Some(window) = crate::main_view::window(app) {
        let _ = window.show();
        let _ = window.unminimize();
        let _ = window.set_focus();
    }
}

/// Brings the window and tray icon back after an update install that failed.
///
/// On Windows the updater plugin hides every window and drops the tray icon
/// just before it starts the installer; if the installer then fails to start,
/// the app keeps running and needs both again.
pub fn restore(app: &AppHandle) {
    if app.tray_by_id(TRAY_ID).is_none() {
        if let Err(error) = create(app) {
            crate::diagnostics::warn(&format!("could not restore the tray icon: {error}"));
        }
    }
    show_main(app);
}

const TRAY_ID: &str = "rein";

/// Adds the Open rein / Quit tray icon.
pub fn create(app: &AppHandle) -> tauri::Result<()> {
    let open = MenuItem::with_id(app, "open", "Open rein", true, None::<&str>)?;
    let quit = MenuItem::with_id(app, "quit", "Quit", true, None::<&str>)?;
    let menu = Menu::with_items(app, &[&open, &quit])?;

    let mut builder = TrayIconBuilder::with_id(TRAY_ID)
        .tooltip("rein")
        .menu(&menu)
        // A left click is "show me the app"; the menu is on the right click.
        .show_menu_on_left_click(false)
        .on_menu_event(|app, event| match event.id.as_ref() {
            "open" => show_main(app),
            "quit" => crate::quit::request(app),
            _ => {}
        })
        .on_tray_icon_event(|tray, event| {
            if let TrayIconEvent::Click {
                button: MouseButton::Left,
                button_state: MouseButtonState::Up,
                ..
            } = event
            {
                show_main(tray.app_handle());
            }
        });

    if let Some(icon) = app.default_window_icon() {
        builder = builder.icon(icon.clone());
    }
    builder.build(app)?;
    Ok(())
}

/// Quits rein at the view's request: Settings' Quit button, and Ctrl+Q on
/// Windows and Linux, which have no app menu to carry it. The same path as
/// tray Quit: it asks first while agents run (`quit`), the exit request stops
/// the daemon first, and an update handoff defers it.
#[tauri::command]
pub fn shell_quit(app: AppHandle) {
    crate::diagnostics::info("quit requested from the window");
    crate::quit::request(&app);
}

/// Makes the close button hide or minimize the window instead of quitting.
pub fn watch_window(app: &AppHandle) {
    let Some(window) = crate::main_view::window(app) else {
        return;
    };
    let handle = app.clone();
    let target = window.clone();
    window.on_window_event(move |event| {
        if let WindowEvent::CloseRequested { api, .. } = event {
            let close_target = settings::close_target(
                &handle.state::<ShellSettingsState>(),
                &handle.state::<TrayAvailability>(),
            );
            // A quit closes the window for real: keeping it would keep this
            // process alive. Otherwise, update handoff included, the window
            // is only put away and nothing stops.
            match handle.state::<Quitting>().on_close_requested(close_target) {
                CloseAction::Close => {}
                CloseAction::Hide => {
                    api.prevent_close();
                    let _ = target.hide();
                }
                CloseAction::Minimize => {
                    api.prevent_close();
                    if let Err(error) = target.minimize() {
                        crate::diagnostics::warn(&format!(
                            "could not minimize the window on close: {error}"
                        ));
                        // Some window managers cannot minimize. With a tray
                        // icon the window hides to it; without one it stays
                        // open (Settings says Quit closes rein there).
                        let tray = handle.tray_by_id(TRAY_ID).is_some();
                        if crate::lifecycle::after_failed_minimize(tray) == Some(CloseAction::Hide)
                        {
                            let _ = target.hide();
                        }
                    }
                }
            }
        }
    });
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reopen_always_shows_and_focuses_the_window() {
        // macOS can send Reopen with `has_visible_windows: true` when the
        // window is behind other apps; both cases must reveal it, because a
        // tray-only app has no other way back.
        assert_eq!(reopen_action(false), Reveal::ShowAndFocus);
        assert_eq!(reopen_action(true), Reveal::ShowAndFocus);
    }
}
