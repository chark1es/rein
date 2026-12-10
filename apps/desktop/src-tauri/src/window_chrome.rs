//! The main window's frame (ADR-131).
//!
//! On Windows the window has no native caption bar: the view's own top rows
//! reach the window's edge, its headers drag the window, and it draws quiet
//! minimize, maximize and close buttons itself
//! (`apps/ui/src/lib/platform/windowChrome.ts`). macOS and Linux keep their
//! native frames. The close button asks the window to close like the native
//! one did, so `tray::watch_window` still hides or minimizes it and nothing
//! quits.

use tauri::{Runtime, WebviewWindow};
use tauri_plugin_window_state::StateFlags;

/// Whether this platform draws its own frame instead of the native one.
pub const CUSTOM_FRAME: bool = cfg!(windows);

/// What the window-state plugin saves and restores: size, position and the
/// maximized state remember the user's layout. Visibility stays owned by the
/// shell so the window never flashes before the daemon endpoint is known, and
/// the frame is the shell's call too: every install before ADR-131 saved
/// `decorations: true`, which would bring the native bar back.
pub fn remembered_state() -> StateFlags {
    StateFlags::all() & !StateFlags::VISIBLE & !StateFlags::DECORATIONS
}

/// Takes the native frame off the window where the view draws its own. Runs
/// in setup, before the window is first shown. The Windows 11 shadow (and
/// with it the rounded corners and the resize border outside the window) is
/// asked for explicitly: it is what keeps a frameless window looking native.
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
    /// commands (`windowChrome.ts`); `is_maximized` comes with
    /// `core:default`. Nothing else about the window is granted.
    #[test]
    fn the_capability_grants_only_what_the_window_controls_use() {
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
}
