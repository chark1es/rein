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
//!   window from a copy of the entry whose `trafficLightPosition` centres the
//!   lights on the header row (`main_window_config`). That copy is what tao
//!   stores as the window's inset, so fullscreen exit and title changes
//!   re-apply the measured position too.
//!
//! Three commands finish the native behaviour the view cannot reach itself:
//! `window_snap_layouts` opens Windows 11's snap-layout menu (the native
//! maximize button's hover flyout) by sending Win+Z, as `tauri-plugin-decorum`
//! does; `window_title_double_click` does what the person's macOS setting
//! says a title-bar double-click does; and `window_start_drag` moves the
//! window on macOS from a press the shell numbered (see `window_start_drag`).

use tauri::{Runtime, WebviewWindow};
use tauri_plugin_window_state::StateFlags;

use crate::title_bar::{
    ButtonMetrics, HEADER_HEIGHT, PressId, PressProbe, TRAFFIC_LIGHTS_X, traffic_light_centre,
    traffic_light_y,
};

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

/// The main window's config entry, with the traffic lights' inset that
/// centres them on the header row for the measured close `button` (or the
/// entry's static one when measuring failed or made no sense), and a line for
/// the diagnostics log.
///
/// The inset goes into the entry itself, not only the builder: Tauri hands
/// the entry's `trafficLightPosition` to tao, which stores it and re-applies
/// it whenever AppKit puts the lights back (leaving fullscreen, a title
/// change). The builder's own setter reaches only the webview's copy.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn main_window_config(
    config: &tauri::Config,
    button: Option<ButtonMetrics>,
) -> Result<(tauri::utils::config::WindowConfig, String), String> {
    let mut window = config
        .app
        .windows
        .iter()
        .find(|window| window.label == "main")
        .cloned()
        .ok_or("the config has no main window")?;
    let fallback = window
        .traffic_light_position
        .as_ref()
        .map(|position| position.y);
    let Some(button) = button else {
        return Ok((
            window,
            "traffic lights: could not measure the close button; keeping the static inset"
                .to_owned(),
        ));
    };
    let Some(y) = traffic_light_y(HEADER_HEIGHT / 2.0, button) else {
        return Ok((
            window,
            format!(
                "traffic lights: measured metrics {button:?} make no sense; keeping the static inset"
            ),
        ));
    };
    window.traffic_light_position = Some(tauri::utils::config::LogicalPosition {
        x: TRAFFIC_LIGHTS_X,
        y,
    });
    let note = format!(
        "traffic lights: close button {}pt tall, {}pt from the title bar's bottom; inset y {y} centres them at {}pt (the static {} would put them at {}pt)",
        button.height,
        button.bottom,
        traffic_light_centre(y, button),
        fallback.unwrap_or_default(),
        fallback
            .map(|fallback| traffic_light_centre(fallback, button))
            .unwrap_or_default(),
    );
    Ok((window, note))
}

/// Builds the macOS main window from its config entry with the traffic
/// lights' inset measured on this Mac (`main_window_config`). Runs in setup,
/// on the main thread, before anything looks the window up. Returns the
/// window and a line for the diagnostics log.
#[cfg(target_os = "macos")]
pub fn build_macos_main_window<R: Runtime>(
    app: &tauri::AppHandle<R>,
) -> Result<(WebviewWindow<R>, String), String> {
    let (config, note) = main_window_config(app.config(), macos::close_button_metrics())?;
    let window = tauri::WebviewWindowBuilder::from_config(app, &config)
        .map_err(|error| error.to_string())?
        .build()
        .map_err(|error| error.to_string())?;
    Ok((window, note))
}

/// What the shell runs in the page at a left mouse-down on the view: the
/// question about that press (`windowChrome.ts`, `installWindowDrag`). The
/// page pairs it with its own `mousedown` for the press and answers with
/// `window_start_drag(id)` if that went down on an empty part of a drag
/// region.
#[cfg_attr(not(target_os = "macos"), allow(dead_code))]
pub fn drag_probe_script(probe: &PressProbe) -> String {
    let question = serde_json::json!({
        "id": probe.id,
        "x": probe.at.x,
        "y": probe.at.y,
        "width": probe.view.width,
        "height": probe.view.height,
        "clicks": probe.clicks,
        "drag": probe.ask.drag,
        "page": probe.ask.page,
        "at": probe.wall_ms,
    });
    format!("window.__reinWindowDragProbe?.({question});")
}

/// Starts watching the main window's presses for `window_start_drag`. Runs
/// once in setup, on the main thread. Does nothing outside macOS.
pub fn install_drag_monitor<R: Runtime>(window: &WebviewWindow<R>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let ns_window = window.ns_window().map_err(|error| error.to_string())?;
        let page = window.clone();
        let probe = move |probe: PressProbe| {
            if let Err(error) = page.eval(drag_probe_script(&probe)) {
                crate::diagnostics::warn(&format!("could not ask the view about a drag: {error}"));
            }
        };
        // Runs after the monitor's handler has returned: the drag starts
        // its own event loop.
        let target = window.clone();
        let retry = move |press: PressId| {
            if let Err(error) = drag_on_main_thread(&target, press) {
                crate::diagnostics::warn(&format!("could not retry a drag: {error}"));
            }
        };
        // SAFETY: Tauri hands out the window's live NSWindow; setup runs on
        // the main thread, which owns it.
        macos::install_monitor(
            unsafe { &*ns_window.cast::<objc2_app_kit::NSWindow>() },
            Box::new(probe),
            Box::new(retry),
        )
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = window;
        Ok(())
    }
}

/// Drags `window` from press `press` on the main thread, if it is still the
/// current one and held (`macos::start_drag`).
#[cfg(target_os = "macos")]
fn drag_on_main_thread<R: Runtime>(window: &WebviewWindow<R>, press: PressId) -> tauri::Result<()> {
    let target = window.clone();
    window.run_on_main_thread(move || {
        let Some(mtm) = objc2::MainThreadMarker::new() else {
            return;
        };
        if let Ok(ns_window) = target.ns_window() {
            // SAFETY: Tauri hands out the window's live NSWindow, and this
            // closure runs on the main thread, which owns it.
            let ns_window = unsafe { &*ns_window.cast::<objc2_app_kit::NSWindow>() };
            macos::start_drag(ns_window, mtm, press);
        }
    })
}

/// Moves the window from a press on an empty part of one of the view's drag
/// regions; `press` is the id the shell gave that press (macOS only).
///
/// On macOS the view's request arrives over IPC after AppKit has finished
/// with the mouse-down, so `NSApp.currentEvent` is nil or an unrelated
/// event, and tao's `drag_window` (what `start_dragging` runs) gives up on
/// it. So the shell numbers each mouse-down on the main window, keeps the
/// current one (`install_drag_monitor`, `title_bar::Presses`), and asks the
/// page about it with its id. The page's yes names that id, and the shell
/// drags only if it is still the current press, held, on this window;
/// otherwise (a click already released, or any newer press) it does nothing.
/// Elsewhere it is `start_dragging`, which drags from the press being handled.
#[tauri::command]
pub fn window_start_drag<R: Runtime>(
    window: WebviewWindow<R>,
    press: PressId,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        drag_on_main_thread(&window, press).map_err(|error| error.to_string())
    }
    #[cfg(not(target_os = "macos"))]
    {
        let _ = press;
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

    use crate::title_bar::{
        ButtonMetrics, Point, PressId, PressProbe, Presses, Size, ask_the_view, press_wall_ms,
        primary_held,
    };

    /// Asks the page whether a press may move the window.
    pub type Probe = Box<dyn Fn(PressProbe)>;
    /// Tries an approved press once more, after the monitor's handler returns.
    pub type Retry = Box<dyn Fn(PressId)>;

    thread_local! {
        /// The main window's current left press and its id, until its mouse-up.
        static PRESSES: RefCell<Presses<Retained<NSEvent>>> = const { RefCell::new(Presses::new()) };
        /// The local event monitor, kept for the app's lifetime.
        static MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
        /// The main window, compared by identity: a window number may not
        /// exist yet before the window is first shown.
        static MAIN: RefCell<Option<Weak<NSWindow>>> = const { RefCell::new(None) };
    }

    /// The main window `event` happened in, if it did.
    fn in_main_window(event: &NSEvent, mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
        let window = event.window(mtm)?;
        let main = MAIN.with_borrow(|main| main.as_ref().and_then(Weak::load))?;
        std::ptr::eq(&*main, &*window).then_some(window)
    }

    /// Where `event` happened in `window`'s content view (which the webview
    /// fills), from its top-left corner, and the view's size, in points.
    fn in_view(window: &NSWindow, event: &NSEvent) -> Option<(Point, Size)> {
        let content = window.contentView()?;
        let point = content.convertPoint_fromView(event.locationInWindow(), None);
        let bounds = content.bounds();
        let y = if content.isFlipped() {
            point.y
        } else {
            bounds.size.height - point.y
        };
        Some((
            Point { x: point.x, y },
            Size {
                width: bounds.size.width,
                height: bounds.size.height,
            },
        ))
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
                // tao resizes the view two levels up (the title bar's
                // container) and keeps the buttons where they sit in it, so
                // the offset is measured in that view, whatever lies between.
                // SAFETY: AppKit view tree reads on the main thread.
                let container = unsafe { close.superview() }
                    .and_then(|parent| unsafe { parent.superview() })?;
                // A deferred window that was never shown may not have laid
                // out its title bar yet: lay out the whole frame (the title
                // bar's container sits above the content view) before
                // reading anything, or the frames can still be zero.
                // SAFETY: as above.
                let frame_view = probe
                    .contentView()
                    .and_then(|content| unsafe { content.superview() });
                if let Some(frame_view) = frame_view {
                    frame_view.layoutSubtreeIfNeeded();
                }
                container.layoutSubtreeIfNeeded();
                let frame = container.convertRect_fromView(close.bounds(), Some(&close));
                let bounds = container.bounds();
                Some(ButtonMetrics {
                    height: frame.size.height,
                    bottom: crate::title_bar::bottom_offset(
                        container.isFlipped(),
                        bounds.origin.y,
                        bounds.size.height,
                        frame.origin.y,
                        frame.size.height,
                    ),
                })
            });
        probe.close();
        metrics
    }

    pub fn install_monitor(
        main_window: &NSWindow,
        probe: Probe,
        retry: Retry,
    ) -> Result<(), String> {
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        MAIN.set(Some(Weak::new(main_window)));
        if MONITOR.with_borrow(Option::is_some) {
            return Ok(());
        }
        let handler = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit hands the monitor a live event.
            let seen = unsafe { event.as_ref() };
            match seen.r#type() {
                NSEventType::LeftMouseDown => {
                    let ask = match in_main_window(seen, mtm) {
                        Some(window) => press_down(&window, seen),
                        None => {
                            PRESSES.with_borrow_mut(Presses::up);
                            None
                        }
                    };
                    // The borrow has ended before the page is asked.
                    if let Some(question) = ask {
                        probe(question);
                    }
                }
                NSEventType::LeftMouseDragged => {
                    let again = in_main_window(seen, mtm)
                        .and_then(|_| PRESSES.with_borrow_mut(Presses::dragged));
                    if let Some(id) = again {
                        retry(id);
                    }
                }
                NSEventType::LeftMouseUp => PRESSES.with_borrow_mut(Presses::up),
                _ => {}
            }
            event.as_ptr()
        });
        let mask =
            NSEventMask::LeftMouseDown | NSEventMask::LeftMouseDragged | NSEventMask::LeftMouseUp;
        // SAFETY: the handler returns the event it was given, never a dangling
        // pointer.
        let monitor =
            unsafe { NSEvent::addLocalMonitorForEventsMatchingMask_handler(mask, &handler) }
                .ok_or("AppKit refused the event monitor")?;
        MONITOR.set(Some(monitor));
        Ok(())
    }

    /// A left mouse-down on the main window: it becomes the current press
    /// under a new id, and, for a press on the view, returns what to ask the
    /// page about it (`title_bar::PressProbe`). The monitor sees the press
    /// before the window does, so this holds for an inactive window's first
    /// press too, which never reaches the page (WKWebView declines the first
    /// mouse): the question then says so (`page: false`) and dates the press,
    /// so the page can answer from its layout only if nothing changed since.
    /// A press on an empty part of a drag region drags in one go; a press on
    /// a control is never dragged and never half-clicked; a still click only
    /// activates the window.
    fn press_down(window: &NSWindow, press: &NSEvent) -> Option<PressProbe> {
        let id = PRESSES.with_borrow_mut(|presses| presses.down(press.retain()));
        let (at, view) = in_view(window, press)?;
        let fullscreen = window.styleMask().contains(NSWindowStyleMask::FullScreen);
        let ask = ask_the_view(
            press.clickCount(),
            on_view(window, press),
            fullscreen,
            window.isKeyWindow(),
        )?;
        Some(PressProbe {
            id,
            at,
            view,
            clicks: press.clickCount(),
            ask,
            wall_ms: wall_ms(press),
        })
    }

    /// When `press` went down, on the page's `Date.now()` clock.
    fn wall_ms(press: &NSEvent) -> Option<f64> {
        let now = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs_f64()
            * 1000.0;
        let uptime = objc2_foundation::NSProcessInfo::processInfo().systemUptime();
        press_wall_ms(now, uptime, press.timestamp())
    }

    /// Whether `press` landed on the view rather than the window's own
    /// title-bar buttons.
    fn on_view(window: &NSWindow, press: &NSEvent) -> bool {
        window
            .contentView()
            .and_then(|content| {
                // SAFETY: AppKit view tree reads on the main thread.
                let frame_view = unsafe { content.superview() }?;
                let hit = frame_view.hitTest(press.locationInWindow())?;
                Some(hit.isDescendantOf(&content))
            })
            .unwrap_or(false)
    }

    /// Drags `window` with press `id`, if it is still the current one, held,
    /// and on this window; the press is then approved for one retry on a
    /// drag event (`Presses::dragged`).
    pub fn start_drag(window: &NSWindow, mtm: MainThreadMarker, id: PressId) {
        // Cloned out first: the drag runs AppKit's loop, whose mouse-up
        // clears the press through the monitor.
        let Some(press) = PRESSES.with_borrow_mut(|presses| presses.approve(id).cloned()) else {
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

    /// The macOS config as Tauri reads it there: the base file with the
    /// macOS one merged over it.
    fn macos_config() -> tauri::Config {
        let mut config: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.conf.json")).expect("config json");
        let macos: serde_json::Value =
            serde_json::from_str(include_str!("../tauri.macos.conf.json")).expect("config json");
        config["app"]["windows"] = macos["app"]["windows"].clone();
        serde_json::from_value(config).expect("a Tauri config")
    }

    fn lights(window: &tauri::utils::config::WindowConfig) -> (f64, f64) {
        let position = window
            .traffic_light_position
            .as_ref()
            .expect("trafficLightPosition");
        (position.x, position.y)
    }

    /// DeepSeek round 1: the measured inset must be in the window entry the
    /// builder is made from, which is where tao takes the inset it re-applies
    /// after fullscreen and title changes, not only in the webview's copy.
    #[test]
    fn the_window_is_built_from_an_entry_carrying_the_measured_inset() {
        let config = macos_config();
        let button = ButtonMetrics {
            height: 16.0,
            bottom: 6.0,
        };
        let (window, note) = main_window_config(&config, Some(button)).expect("main window");
        assert_eq!(window.label, "main");
        let (x, y) = lights(&window);
        assert_eq!(x, TRAFFIC_LIGHTS_X);
        assert_eq!(traffic_light_centre(y, button), HEADER_HEIGHT / 2.0);
        assert_ne!(y, 33.5, "a Mac whose buttons differ gets its own inset");
        assert!(note.contains("centres them at 30pt"), "{note}");
        // Everything else is the entry as written.
        let mut written = config.app.windows[0].clone();
        written.traffic_light_position = window.traffic_light_position.clone();
        assert_eq!(window, written);
    }

    #[test]
    fn without_a_sane_measurement_the_static_inset_stays() {
        let config = macos_config();
        let (window, note) = main_window_config(&config, None).expect("main window");
        assert_eq!(lights(&window), (TRAFFIC_LIGHTS_X, 33.5));
        assert!(note.contains("could not measure"), "{note}");
        let zero = ButtonMetrics {
            height: 0.0,
            bottom: 0.0,
        };
        let (window, note) = main_window_config(&config, Some(zero)).expect("main window");
        assert_eq!(lights(&window), (TRAFFIC_LIGHTS_X, 33.5));
        assert!(note.contains("make no sense"), "{note}");
    }

    #[test]
    fn the_drag_probe_asks_the_page_with_plain_values() {
        use crate::title_bar::{Ask, Point, Size};
        let mut probe = PressProbe {
            id: 7,
            at: Point { x: 300.5, y: 20.0 },
            view: Size {
                width: 1440.0,
                height: 900.0,
            },
            clicks: 1,
            ask: Ask {
                drag: true,
                page: false,
            },
            wall_ms: Some(1_765_400_000_123.5),
        };
        let script = drag_probe_script(&probe);
        let question = script
            .strip_prefix("window.__reinWindowDragProbe?.(")
            .and_then(|rest| rest.strip_suffix(");"))
            .expect("one call");
        let question: serde_json::Value = serde_json::from_str(question).expect("json");
        assert_eq!(
            question,
            serde_json::json!({
                "id": 7, "x": 300.5, "y": 20.0, "width": 1440.0, "height": 900.0,
                "clicks": 1, "drag": true, "page": false, "at": 1_765_400_000_123.5,
            })
        );
        probe.wall_ms = None;
        assert!(drag_probe_script(&probe).contains(r#""at":null"#));
    }
}
