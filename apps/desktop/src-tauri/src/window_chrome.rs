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
//!
//! Two commands finish the native behaviour the view cannot reach itself:
//! `window_snap_layouts` opens Windows 11's snap-layout menu (the native
//! maximize button's hover flyout) by sending Win+Z, as `tauri-plugin-decorum`
//! does, and `window_title_double_click` does what the person's macOS setting
//! says a title-bar double-click does.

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

/// One key event in a synthesized key chord.
#[cfg_attr(not(windows), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct KeyStroke {
    /// The Windows virtual-key code.
    pub key: u16,
    /// `true` for the key's release.
    pub up: bool,
}

/// The left Windows key's virtual-key code (`VK_LWIN`).
#[cfg_attr(not(windows), allow(dead_code))]
pub const VK_LWIN: u16 = 0x5B;
/// The Z key's virtual-key code (`VK_Z`).
#[cfg_attr(not(windows), allow(dead_code))]
pub const VK_Z: u16 = 0x5A;

/// Win+Z, which opens Windows 11's snap layouts for the focused window. Sent as
/// one batch with Z released before Win, so the Win key's release never opens
/// Start on its own.
#[cfg_attr(not(windows), allow(dead_code))]
pub fn snap_layout_keys() -> [KeyStroke; 4] {
    [
        KeyStroke {
            key: VK_LWIN,
            up: false,
        },
        KeyStroke {
            key: VK_Z,
            up: false,
        },
        KeyStroke {
            key: VK_Z,
            up: true,
        },
        KeyStroke {
            key: VK_LWIN,
            up: true,
        },
    ]
}

/// Opens the snap-layout menu, as hovering the native maximize button does.
/// The view calls it after the pointer rests on its maximize button. Does
/// nothing outside Windows.
#[tauri::command]
pub fn window_snap_layouts() -> Result<(), String> {
    #[cfg(windows)]
    {
        send_keys(&snap_layout_keys())
    }
    #[cfg(not(windows))]
    {
        Ok(())
    }
}

#[cfg(windows)]
fn send_keys(strokes: &[KeyStroke]) -> Result<(), String> {
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{
        INPUT, INPUT_0, INPUT_KEYBOARD, KEYBDINPUT, KEYEVENTF_KEYUP, SendInput,
    };
    let inputs: Vec<INPUT> = strokes
        .iter()
        .map(|stroke| INPUT {
            r#type: INPUT_KEYBOARD,
            Anonymous: INPUT_0 {
                ki: KEYBDINPUT {
                    wVk: stroke.key,
                    wScan: 0,
                    dwFlags: if stroke.up { KEYEVENTF_KEYUP } else { 0 },
                    time: 0,
                    dwExtraInfo: 0,
                },
            },
        })
        .collect();
    let size = i32::try_from(std::mem::size_of::<INPUT>()).map_err(|error| error.to_string())?;
    let count = u32::try_from(inputs.len()).map_err(|error| error.to_string())?;
    // SAFETY: `inputs` is a live slice of `count` initialised keyboard INPUTs,
    // and `size` is the size of one.
    let sent = unsafe { SendInput(count, inputs.as_ptr(), size) };
    if sent == count {
        Ok(())
    } else {
        Err(format!("sent {sent} of {count} key events"))
    }
}

/// What a double-click on the title bar does on macOS.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DoubleClickAction {
    /// Zoom: maximize, or restore a maximized window.
    Zoom,
    Minimize,
    Nothing,
}

/// Maps the person's setting to an action, as AppKit and Electron do:
/// `AppleActionOnDoubleClick` ("Maximize", "Fill", "Minimize", "None") wins;
/// without it the older `AppleMiniaturizeOnDoubleClick` decides between
/// minimize and zoom, and zoom is the default.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn double_click_action(action: Option<&str>, miniaturize: bool) -> DoubleClickAction {
    match action {
        Some("Minimize") => DoubleClickAction::Minimize,
        Some("None") => DoubleClickAction::Nothing,
        Some(_) => DoubleClickAction::Zoom,
        None if miniaturize => DoubleClickAction::Minimize,
        None => DoubleClickAction::Zoom,
    }
}

#[cfg(target_os = "macos")]
fn macos_double_click_setting() -> DoubleClickAction {
    use objc2_foundation::{NSString, NSUserDefaults};
    // The standard defaults search the global domain, where System Settings
    // writes both keys.
    let defaults = NSUserDefaults::standardUserDefaults();
    let action = defaults
        .stringForKey(&NSString::from_str("AppleActionOnDoubleClick"))
        .map(|value| value.to_string());
    let miniaturize = defaults.boolForKey(&NSString::from_str("AppleMiniaturizeOnDoubleClick"));
    double_click_action(action.as_deref(), miniaturize)
}

/// A double-click on the view's title-bar area on macOS: zoom, minimize or
/// nothing, as the person set it in System Settings. Elsewhere it toggles
/// maximize, which is what those platforms' title bars do.
#[tauri::command]
pub fn window_title_double_click<R: Runtime>(window: WebviewWindow<R>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    let action = macos_double_click_setting();
    #[cfg(not(target_os = "macos"))]
    let action = DoubleClickAction::Zoom;
    let result = match action {
        DoubleClickAction::Zoom => {
            if window.is_maximized().map_err(|error| error.to_string())? {
                window.unmaximize()
            } else {
                window.maximize()
            }
        }
        DoubleClickAction::Minimize => window.minimize(),
        DoubleClickAction::Nothing => Ok(()),
    };
    result.map_err(|error| error.to_string())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn win_z_is_sent_as_one_chord_that_releases_z_before_win() {
        let keys = snap_layout_keys();
        assert_eq!(
            keys,
            [
                KeyStroke {
                    key: VK_LWIN,
                    up: false
                },
                KeyStroke {
                    key: VK_Z,
                    up: false
                },
                KeyStroke {
                    key: VK_Z,
                    up: true
                },
                KeyStroke {
                    key: VK_LWIN,
                    up: true
                },
            ]
        );
        // Every key pressed is released, Win last.
        assert_eq!(keys.iter().filter(|key| key.up).count(), 2);
        assert_eq!(keys.last().map(|key| key.key), Some(VK_LWIN));
    }

    #[test]
    fn a_title_double_click_follows_the_macos_setting() {
        use DoubleClickAction::*;
        assert_eq!(double_click_action(Some("Maximize"), false), Zoom);
        assert_eq!(double_click_action(Some("Fill"), false), Zoom);
        assert_eq!(double_click_action(Some("Minimize"), false), Minimize);
        assert_eq!(double_click_action(Some("None"), false), Nothing);
        // The newer key wins over the older one.
        assert_eq!(double_click_action(Some("Maximize"), true), Zoom);
        // Without it, the older key decides; zoom is the default.
        assert_eq!(double_click_action(None, true), Minimize);
        assert_eq!(double_click_action(None, false), Zoom);
    }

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
