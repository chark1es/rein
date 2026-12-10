//! The main window's frame (ADR-131), as in T3 Code.
//!
//! - **Windows and Linux:** no native frame. The view's own top rows reach the
//!   window's edge, its headers drag the window, and it draws quiet minimize,
//!   maximize and close buttons itself
//!   (`apps/ui/src/lib/platform/windowChrome.ts`). The close button asks the
//!   window to close like the native one did, so `tray::watch_window` still
//!   hides or minimizes it and nothing quits.
//! - **macOS:** the native traffic lights stay, inset over the view's header
//!   row: an overlay title bar with a hidden title. Tauri 2.12 offers the
//!   title-bar style at run time but not the hidden title or the traffic
//!   lights' position, so all three come from `tauri.macos.conf.json`, whose
//!   window entry repeats the base one (config merges as JSON Merge Patch,
//!   which replaces arrays); a test keeps the two in step.

use tauri::{Runtime, WebviewWindow};
use tauri_plugin_window_state::StateFlags;

/// Whether this platform draws its own window controls instead of a native frame.
pub const CUSTOM_FRAME: bool = cfg!(any(windows, target_os = "linux"));

/// What the window-state plugin saves and restores: size, position and the
/// maximized state remember the user's layout. Visibility stays owned by the
/// shell so the window never flashes before the daemon endpoint is known, and
/// the frame is the shell's call too: every install before ADR-131 saved
/// `decorations: true`, which would bring the native frame back.
pub fn remembered_state() -> StateFlags {
    StateFlags::all() & !StateFlags::VISIBLE & !StateFlags::DECORATIONS
}

/// Takes the native frame off the window where the view draws its own. Runs
/// in setup, before the window is first shown. On Windows the undecorated
/// shadow keeps the Windows 11 shadow, rounded corners and the resize border
/// outside the window; Linux has no such shadow (the call does nothing there)
/// and Tauri resizes an undecorated window from a 5 px inset at its edges.
/// macOS keeps its frame: its title bar comes from `tauri.macos.conf.json`.
pub fn apply<R: Runtime>(window: &WebviewWindow<R>) -> tauri::Result<()> {
    if !CUSTOM_FRAME {
        return Ok(());
    }
    window.set_decorations(false)?;
    window.set_shadow(true)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_frame_and_visibility_are_never_restored() {
        let flags = remembered_state();
        assert!(!flags.contains(StateFlags::DECORATIONS));
        assert!(!flags.contains(StateFlags::VISIBLE));
        assert!(flags.contains(StateFlags::SIZE));
        assert!(flags.contains(StateFlags::POSITION));
        assert!(flags.contains(StateFlags::MAXIMIZED));
    }

    /// The view's window controls and drag regions call exactly these
    /// commands (`windowChrome.ts`); `is_maximized` and `is_fullscreen` come
    /// with `core:default`. Nothing else about the window is granted.
    #[test]
    fn the_capability_grants_only_what_the_window_chrome_uses() {
        let capability: serde_json::Value =
            serde_json::from_str(include_str!("../capabilities/default.json"))
                .expect("capability json");
        let mut window: Vec<&str> = capability["permissions"]
            .as_array()
            .expect("permissions")
            .iter()
            .filter_map(|permission| permission.as_str())
            .filter(|permission| permission.starts_with("core:window:"))
            .collect();
        window.sort_unstable();
        assert_eq!(
            window,
            [
                "core:window:allow-close",
                "core:window:allow-minimize",
                "core:window:allow-start-dragging",
                "core:window:allow-toggle-maximize",
            ]
        );
    }

    fn main_window(config: &str) -> serde_json::Map<String, serde_json::Value> {
        let config: serde_json::Value = serde_json::from_str(config).expect("config json");
        let windows = config["app"]["windows"].as_array().expect("app.windows");
        assert_eq!(windows.len(), 1, "one window entry");
        windows[0].as_object().expect("window entry").clone()
    }

    /// The macOS window entry is the base one plus the title-bar keys, so a
    /// change to the base window can never be lost on macOS.
    #[test]
    fn the_macos_window_is_the_base_window_with_an_inset_title_bar() {
        let base = main_window(include_str!("../tauri.conf.json"));
        let mut macos = main_window(include_str!("../tauri.macos.conf.json"));
        assert_eq!(macos.remove("titleBarStyle"), Some("Overlay".into()));
        assert_eq!(macos.remove("hiddenTitle"), Some(true.into()));
        let lights = macos
            .remove("trafficLightPosition")
            .expect("trafficLightPosition");
        assert_eq!(lights["x"], 16.0);
        // Centred on the view's 60 px header row: half of it less a light's
        // 7 px radius, as T3 Code positions them on its own top bar.
        assert_eq!(lights["y"], 60.0 / 2.0 - 7.0);
        assert_eq!(macos, base);
    }
}
