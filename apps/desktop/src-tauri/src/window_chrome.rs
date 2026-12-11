//! The main window's frame (ADR-131, ADR-133), as in T3 Code.
//!
//! - **Windows and Linux:** no native frame. The view's own top rows reach the
//!   window's edge, its headers drag the window, and it draws quiet minimize,
//!   maximize and close buttons itself
//!   (`apps/ui/src/lib/platform/windowChrome.ts`). The close button asks the
//!   window to close like the native one did, so `tray::watch_window` still
//!   hides or minimizes it and nothing quits.
//! - **macOS:** the native traffic lights stay, inset over the view's header
//!   row: an overlay title bar with a hidden title, from
//!   `tauri.macos.conf.json`, whose window entry repeats the base one (config
//!   merges as JSON Merge Patch, which replaces arrays); a test keeps the two
//!   in step. Tauri 2.12 can set the lights' position only when a window is
//!   built, and where a given position puts them depends on the macOS
//!   version's button metrics, so that entry is not created from config
//!   (`create: false`): setup measures this Mac's close button and builds the
//!   window with the inset that centres the lights on the header row
//!   (`build_macos_main_window`). tao keeps that inset and re-applies it after
//!   fullscreen and title changes.
//!
//! Three commands finish the native behaviour the view cannot reach itself:
//! `window_snap_layouts` opens Windows 11's snap-layout menu (the native
//! maximize button's hover flyout) by sending Win+Z, as `tauri-plugin-decorum`
//! does; `window_title_double_click` does what the person's macOS setting
//! says a title-bar double-click does; and `window_start_drag` moves the
//! window on macOS from the press the shell saw (see `start_drag`).

use tauri::{Runtime, WebviewWindow};
use tauri_plugin_window_state::StateFlags;

#[cfg(target_os = "macos")]
use crate::title_bar::{HEADER_HEIGHT, TRAFFIC_LIGHTS_X, traffic_light_centre, traffic_light_y};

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

/// Builds the macOS main window from its config entry with the traffic
/// lights' inset measured on this Mac. Runs in setup, on the main thread,
/// before anything looks the window up. Returns the window and a line for
/// the diagnostics log.
#[cfg(target_os = "macos")]
pub fn build_macos_main_window<R: Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<(WebviewWindow<R>, String), String> {
    use tauri::LogicalPosition;
    let config = app
        .config()
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .cloned()
        .ok_or("the config has no main window")?;
    let fallback = config
        .traffic_light_position
        .as_ref()
        .map(|position| position.y);
    let mut builder = tauri::WebviewWindowBuilder::from_config(app, &config)
        .map_err(|error| error.to_string())?;
    let note = match macos::close_button_metrics() {
        Some(button) => match traffic_light_y(HEADER_HEIGHT / 2.0, button) {
            Some(y) => {
                builder = builder.traffic_light_position(LogicalPosition::new(TRAFFIC_LIGHTS_X, y));
                format!(
                    "traffic lights: close button {}pt tall, {}pt from the title bar's bottom; inset y {y} centres them at {}pt (the static {} would put them at {}pt)",
                    button.height,
                    button.bottom,
                    traffic_light_centre(y, button),
                    fallback.unwrap_or_default(),
                    fallback
                        .map(|fallback| traffic_light_centre(fallback, button))
                        .unwrap_or_default(),
                )
            }
            None => format!(
                "traffic lights: measured metrics {button:?} make no sense; keeping the static inset"
            ),
        },
        None => "traffic lights: could not measure the close button; keeping the static inset"
            .to_owned(),
    };
    let window = builder.build().map_err(|error| error.to_string())?;
    Ok((window, note))
}

/// Starts watching presses for `start_drag` and the inactive-window drag.
/// Runs once in setup, on the main thread. Does nothing outside macOS.
pub fn install_drag_monitor<R: Runtime>(window: &WebviewWindow<R>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let ns_window = window.ns_window().map_err(|error| error.to_string())?;
        // SAFETY: Tauri hands out the window's live NSWindow; setup runs on
        // the main thread, which owns it.
        macos::install_monitor(unsafe { &*ns_window.cast::<objc2_app_kit::NSWindow>() })
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        Ok(())
    }
}

/// Moves the window from a press on one of the view's drag regions.
///
/// On macOS the view's request arrives over IPC after AppKit has finished
/// with the mouse-down, so `NSApp.currentEvent` is nil or an unrelated
/// event, and tao's `drag_window` (what `start_dragging` runs) gives up on
/// it. The shell remembers the last mouse-down instead (`install_drag_monitor`)
/// and drags with that, if the primary button is still held and the press
/// was on this window; otherwise (a quick click already released) it does
/// nothing. Elsewhere it is `start_dragging`.
#[tauri::command]
pub fn window_start_drag<R: Runtime>(window: WebviewWindow<R>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let target = window.clone();
        window
            .run_on_main_thread(move || {
                let Some(mtm) = objc2::MainThreadMarker::new() else {
                    return;
                };
                if let Ok(ns_window) = target.ns_window() {
                    // SAFETY: as above; this closure runs on the main thread.
                    let ns_window = unsafe { &*ns_window.cast::<objc2_app_kit::NSWindow>() };
                    macos::start_drag(ns_window, mtm);
                }
            })
            .map_err(|error| error.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        window.start_dragging().map_err(|error| error.to_string())
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
    use std::ptr::NonNull;

    use block2::RcBlock;
    use objc2::rc::{Retained, Weak};
    use objc2::runtime::AnyObject;
    use objc2::{MainThreadMarker, MainThreadOnly, Message};
    use objc2_app_kit::{
        NSBackingStoreType, NSEvent, NSEventMask, NSEventType, NSWindow, NSWindowButton,
        NSWindowStyleMask, NSWindowTitleVisibility,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    use crate::title_bar::{ButtonMetrics, first_press_drags, primary_held};

    thread_local! {
        /// The last left mouse-down on the main window, until its mouse-up.
        static PRESS: RefCell<Option<Retained<NSEvent>>> = const { RefCell::new(None) };
        /// The local event monitor, kept for the app's lifetime.
        static MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
        /// The main window, compared by identity: a window number may not
        /// exist yet before the window is first shown.
        static MAIN: RefCell<Option<Weak<NSWindow>>> = const { RefCell::new(None) };
    }

    /// Whether `event` happened in the main window.
    fn in_main_window(event: &NSEvent, mtm: MainThreadMarker) -> bool {
        let Some(window) = event.window(mtm) else {
            return false;
        };
        MAIN.with_borrow(|main| {
            main.as_ref()
                .and_then(Weak::load)
                .is_some_and(|main| std::ptr::eq(&*main, &*window))
        })
    }

    /// The close button's metrics in a window styled like the main one (an
    /// overlay title bar with a hidden title), measured in a window that is
    /// never shown.
    pub fn close_button_metrics() -> Option<ButtonMetrics> {
        let mtm = MainThreadMarker::new()?;
        let style = NSWindowStyleMask::Titled
            | NSWindowStyleMask::Closable
            | NSWindowStyleMask::Miniaturizable
            | NSWindowStyleMask::Resizable
            | NSWindowStyleMask::FullSizeContentView;
        let rect = NSRect::new(NSPoint::new(0.0, 0.0), NSSize::new(480.0, 320.0));
        // SAFETY: a plain, deferred, never-shown window, created and closed
        // on the main thread.
        let probe = unsafe {
            NSWindow::initWithContentRect_styleMask_backing_defer(
                NSWindow::alloc(mtm),
                rect,
                style,
                NSBackingStoreType::Buffered,
                true,
            )
        };
        // SAFETY: the `Retained` owns the window; closing must not free it too.
        unsafe { probe.setReleasedWhenClosed(false) };
        probe.setExcludedFromWindowsMenu(true);
        probe.setTitlebarAppearsTransparent(true);
        probe.setTitleVisibility(NSWindowTitleVisibility::Hidden);
        let metrics = probe
            .standardWindowButton(NSWindowButton::CloseButton)
            .and_then(|close| {
                let frame = close.frame();
                // SAFETY: reading the button's superview on the main thread.
                let parent = unsafe { close.superview() }?;
                let bottom = if parent.isFlipped() {
                    parent.frame().size.height - frame.origin.y - frame.size.height
                } else {
                    frame.origin.y
                };
                Some(ButtonMetrics {
                    height: frame.size.height,
                    bottom,
                })
            });
        probe.close();
        metrics
    }

    pub fn install_monitor(main_window: &NSWindow) -> Result<(), String> {
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        MAIN.set(Some(Weak::new(main_window)));
        if MONITOR.with_borrow(Option::is_some) {
            return Ok(());
        }
        let handler = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit hands the monitor a live event.
            let press = unsafe { event.as_ref() };
            let kind = press.r#type();
            if kind == NSEventType::LeftMouseDown && in_main_window(press, mtm) {
                PRESS.set(Some(press.retain()));
                first_press(press, mtm);
            } else if kind == NSEventType::LeftMouseUp {
                PRESS.set(None);
            }
            event.as_ptr()
        });
        let mask = NSEventMask::LeftMouseDown | NSEventMask::LeftMouseUp;
        // SAFETY: the handler returns the event it was given, never a dangling
        // pointer.
        let monitor =
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &handler) }
                .ok_or("AppKit refused the event monitor")?;
        MONITOR.set(Some(monitor));
        Ok(())
    }

    /// An inactive window's first press in the header strip: drag it now,
    /// while the press is the current event (`first_press_drags`).
    fn first_press(press: &NSEvent, mtm: MainThreadMarker) {
        let Some(window) = press.window(mtm) else {
            return;
        };
        if window.isKeyWindow() {
            return;
        }
        let fullscreen = window.styleMask().contains(NSWindowStyleMask::FullScreen);
        let point = press.locationInWindow();
        let from_top = window.frame().size.height - point.y;
        let on_view = window
            .contentView()
            .and_then(|content| {
                // SAFETY: AppKit view tree reads on the main thread.
                let frame_view = unsafe { content.superview() }?;
                let hit = frame_view.hitTest(point)?;
                Some(hit.isDescendantOf(&content))
            })
            .unwrap_or(false);
        if first_press_drags(fullscreen, from_top, on_view) {
            window.performWindowDragWithEvent(press);
        }
    }

    /// Drags `window` with the remembered mouse-down, if it is still held.
    pub fn start_drag(window: &NSWindow, mtm: MainThreadMarker) {
        // Cloned out first: the drag can run AppKit's loop, whose mouse-up
        // clears `PRESS` through the monitor.
        let Some(press) = PRESS.with_borrow(Clone::clone) else {
            return;
        };
        if !primary_held(NSEvent::pressedMouseButtons()) {
            return;
        }
        let same_window = press
            .window(mtm)
            .is_some_and(|pressed| std::ptr::eq(&*pressed, window));
        if !same_window {
            return;
        }
        window.performWindowDragWithEvent(&press);
    }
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
        // Setup builds it, with the lights' inset measured on the Mac.
        assert_eq!(macos.remove("create"), Some(false.into()));
        let lights = macos
            .remove("trafficLightPosition")
            .expect("trafficLightPosition");
        assert_eq!(lights["x"], crate::title_bar::TRAFFIC_LIGHTS_X);
        // The fallback if measuring fails: on macOS 26 (rein 2.5.0) y = 23
        // put the lights' centre near 19.5 pt, 10.5 pt above the 60 pt
        // header row's middle.
        assert_eq!(lights["y"], 33.5);
        assert_eq!(macos, base);
    }
}
