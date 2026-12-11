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
//! Six commands finish the native behaviour the view cannot reach itself:
//! `window_snap_layouts` opens Windows 11's snap-layout menu (the native
//! maximize button's hover flyout) by sending Win+Z, as `tauri-plugin-decorum`
//! does; `window_system_menu` opens the window's system menu where a
//! right-click on the view's title bar asks for it (ADR-137);
//! `window_title_double_click` does what the person's macOS setting says a
//! title-bar double-click does; and `window_start_drag` moves the window on
//! macOS from the press the page names, and on Windows hands the press the
//! page names, if it is still held, to the system's own caption move, so
//! snap and shake work as on a native title bar (see `window_start_drag`,
//! ADR-137); `window_press` is how the Windows page tells the shell of its
//! presses meanwhile. A finger on Windows is not handed to the caption move,
//! which follows no finger: `window_start_drag` with `touch` starts it and
//! `window_touch_move` moves the window with the page's offsets for it, in
//! the same command, until the finger's lift or cancel (or a newer press).
//! Linux drags with the
//! window plugin's `start_dragging`. On Windows the drag and the system menu
//! each run a modal loop, so both run from the window's own message loop,
//! never inside the page's request; a finger's move runs none and moves the
//! window in its own command (`windows`).

use tauri::{Runtime, WebviewWindow};
use tauri_plugin_window_state::StateFlags;

use crate::title_bar::{
    ButtonMetrics, HEADER_HEIGHT, TRAFFIC_LIGHTS_X, traffic_light_centre, traffic_light_y,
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

/// Opens the window's system menu where a right-click on the view's title
/// bar landed, as a right-click on a native title bar does, and runs the
/// command picked from it (Close asks the window to close, so the tray still
/// hides it). `x` and `y` are that spot in physical pixels from the view's
/// top-left corner (`title_bar::client_point`); a position that makes no
/// sense falls back to the pointer's. The menu runs a modal loop, so this
/// only queues it: the window shows it from its own message loop once this
/// call has returned (`windows::request_menu`). Does nothing outside
/// Windows.
#[tauri::command]
pub fn window_system_menu<R: Runtime>(
    window: WebviewWindow<R>,
    x: f64,
    y: f64,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        let hwnd = window.hwnd().map_err(|error| error.to_string())?;
        windows::request_menu(hwnd.0, crate::title_bar::client_point(x, y))
    }
    #[cfg(not(windows))]
    {
        let _ = (window, x, y);
        Ok(())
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

/// Readies the main window for `window_start_drag`. Runs once in setup, on
/// the main thread. macOS starts watching the window's presses; Windows
/// subclasses the window so a drag runs from its own message loop, after
/// the page's request has returned (`windows::install`). Does nothing on
/// Linux.
pub fn install_drag_monitor<R: Runtime>(window: &WebviewWindow<R>) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let ns_window = window.ns_window().map_err(|error| error.to_string())?;
        // SAFETY: Tauri hands out the window's live NSWindow; setup runs on
        // the main thread, which owns it.
        macos::install_monitor(unsafe { &*ns_window.cast::<objc2_app_kit::NSWindow>() })
    }
    #[cfg(windows)]
    {
        let hwnd = window.hwnd().map_err(|error| error.to_string())?;
        windows::install(hwnd.0)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = window;
        Ok(())
    }
}

/// Moves the window from a press on an empty part of one of the view's drag
/// regions; `pressed_at` is when the page's own mousedown for that press
/// went down, in milliseconds on `Date.now()`'s clock, and on Windows `page`
/// and `seq` number that press as the page counts its presses
/// (`title_bar::PagePress`).
///
/// On macOS the view's request arrives over IPC after AppKit has finished
/// with the mouse-down, so `NSApp.currentEvent` is nil or an unrelated
/// event, and tao's `drag_window` (what `start_dragging` runs) gives up on
/// it. So the shell keeps the current mouse-down on the main window
/// (`install_drag_monitor`, `title_bar::Presses`) and drags with it, but
/// only if it is the press the page named: it went down at `pressed_at`
/// (the press before it did not), and it is still held. Any other request (a
/// click already released, a newer press) does nothing.
///
/// On Windows the shell hands the press to the system's own caption move
/// (`windows::request_drag`), from the window's message loop after this call
/// has returned, with the pointer's screen position packed as Win32
/// expects, and only if the press is still the one the page named: the
/// newest press the page has told of (`window_press`), not released, young,
/// and the primary button still down (`title_bar::PagePresses`). tao's
/// `drag_window` is not used: it posts the address of a local as the
/// position and never checks the press (ADR-137). A finger (`touch`) is
/// not handed to the caption move, which follows the mouse and never a
/// finger: the window remembers where it is and follows the page's offsets
/// for that touch (`window_touch_move`). On Linux it is `start_dragging`,
/// which drags from the press being handled.
#[tauri::command]
pub fn window_start_drag<R: Runtime>(
    window: WebviewWindow<R>,
    pressed_at: Option<f64>,
    page: Option<u32>,
    seq: Option<u64>,
    touch: Option<bool>,
) -> Result<(), String> {
    #[cfg(target_os = "macos")]
    {
        let _ = (page, seq, touch);
        if let Some(pressed_at) = pressed_at.filter(|_| window.label() == "main") {
            macos::request_drag(pressed_at);
        }
        Ok(())
    }
    #[cfg(windows)]
    {
        // The presses are the main window's page's (one shared record), as
        // on macOS: no other window's request acts on them.
        let (Some(pressed_at), Some(page), Some(seq), true) =
            (pressed_at, page, seq, window.label() == "main")
        else {
            return Ok(());
        };
        let hwnd = window.hwnd().map_err(|error| error.to_string())?;
        let press = crate::title_bar::PagePress { page, seq };
        if touch == Some(true) {
            return windows::start_touch_drag(hwnd.0, press, pressed_at);
        }
        windows::request_drag(hwnd.0, press, pressed_at)
    }
    #[cfg(not(any(target_os = "macos", windows)))]
    {
        let _ = (pressed_at, page, seq, touch);
        window.start_dragging().map_err(|error| error.to_string())
    }
}

/// Windows: the page's finger `seq` is `x`, `y` physical pixels from where
/// it went down, so the main window moves that far from where it was then,
/// inside this command, if that touch is still the one moving it: the
/// newest press, not ended (`window_start_drag` with `touch`,
/// `title_bar::PagePresses`). With `end` the finger has ended: `"lift"`
/// moves the window to `x`, `y` the same way, `"cancel"` moves nothing, and
/// after either the drag is over and no later call for that finger does
/// anything. Does nothing elsewhere.
#[tauri::command]
pub fn window_touch_move<R: Runtime>(
    window: WebviewWindow<R>,
    page: u32,
    seq: u64,
    x: f64,
    y: f64,
    end: Option<String>,
) -> Result<(), String> {
    #[cfg(windows)]
    {
        if window.label() != "main" {
            return Ok(());
        }
        let hwnd = window.hwnd().map_err(|error| error.to_string())?;
        let press = crate::title_bar::PagePress { page, seq };
        windows::touch_move(hwnd.0, press, x, y, end.as_deref());
        Ok(())
    }
    #[cfg(not(windows))]
    {
        let _ = (window, page, seq, x, y, end);
        Ok(())
    }
}

/// Windows: the page's report that its primary press `seq` went down
/// (`down`) or was released, sent for a short while after it asked to drag,
/// so a late request never drags from a newer press (`window_start_drag`,
/// `title_bar::PagePresses`). Only the main window's page is heard: the
/// shell keeps one record of presses, the main window's. Does nothing
/// elsewhere.
#[tauri::command]
pub fn window_press<R: Runtime>(window: WebviewWindow<R>, page: u32, seq: u64, down: bool) {
    #[cfg(windows)]
    if window.label() == "main" {
        windows::report_press(crate::title_bar::PagePress { page, seq }, down);
    }
    #[cfg(not(windows))]
    let _ = (window, page, seq, down);
}

/// The Windows main window's own drag and system menu, run from its message
/// loop rather than inside a page request (ADR-137).
///
/// Every command reaches the shell inside WebView2's IPC callback, on the
/// UI thread. A caption move (`WM_NCLBUTTONDOWN` on `HTCAPTION`) and the
/// system menu (`TrackPopupMenu`) each run a modal message loop, which must
/// not start inside that callback. So a command only checks its request and
/// posts the window a private message; the window's subclass handles it once
/// the callback has returned and the loop dispatches it. A finger's move is
/// a plain `SetWindowPos`, with no modal loop, so it runs in its own command.
#[cfg(windows)]
mod windows {
    use std::sync::{Mutex, MutexGuard, OnceLock, PoisonError};
    use std::time::{Instant, SystemTime, UNIX_EPOCH};

    use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, POINT, RECT, WPARAM};
    use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
    use windows_sys::Win32::UI::Input::KeyboardAndMouse::{GetAsyncKeyState, ReleaseCapture};
    use windows_sys::Win32::UI::Shell::{DefSubclassProc, SetWindowSubclass};
    use windows_sys::Win32::UI::WindowsAndMessaging::{
        EnableMenuItem, GWL_STYLE, GetCursorPos, GetSystemMenu, GetSystemMetrics, GetWindowLongW,
        GetWindowRect, HTCAPTION, IsZoomed, MF_BYCOMMAND, MF_ENABLED, MF_GRAYED, PostMessageW,
        RegisterWindowMessageW, SC_CLOSE, SC_MAXIMIZE, SC_MINIMIZE, SC_MOVE, SC_RESTORE, SC_SIZE,
        SM_SWAPBUTTON, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SendMessageW, SetWindowPos,
        TPM_RETURNCMD, TPM_RIGHTBUTTON, TrackPopupMenu, WM_NCLBUTTONDOWN, WM_SYSCOMMAND,
        WS_MAXIMIZEBOX, WS_MINIMIZEBOX, WS_SIZEBOX,
    };

    use crate::title_bar::{
        MenuWindow, PagePress, PagePresses, ShellNow, SystemCommand, lparam_point, point_lparam,
        system_menu_items, windows_primary_held,
    };

    /// This subclass's id on the window ("rein").
    const SUBCLASS_ID: usize = 0x7265_696E;

    /// The private messages the commands post to the window.
    struct Messages {
        drag: u32,
        menu: u32,
    }

    static MESSAGES: OnceLock<Messages> = OnceLock::new();

    /// A message id no other code in the process uses: registered by name,
    /// as tao registers its own.
    fn register(name: &str) -> u32 {
        let wide: Vec<u16> = name.encode_utf16().chain(Some(0)).collect();
        // SAFETY: `wide` is a live, NUL-terminated UTF-16 string.
        unsafe { RegisterWindowMessageW(wide.as_ptr()) }
    }

    fn messages() -> Result<&'static Messages, String> {
        let messages = MESSAGES.get_or_init(|| Messages {
            drag: register("rein.window.drag"),
            menu: register("rein.window.systemMenu"),
        });
        if messages.drag == 0 || messages.menu == 0 {
            return Err("could not register the window's messages".to_owned());
        }
        Ok(messages)
    }

    /// Subclasses the main window. Runs once in setup, on the main thread,
    /// which owns the window.
    pub fn install(hwnd: HWND) -> Result<(), String> {
        messages()?;
        // SAFETY: `hwnd` is the live main window, on the thread that owns
        // it; `subclass` matches SUBCLASSPROC and lives for the program.
        let ok = unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, 0) };
        if ok == 0 {
            return Err("could not subclass the main window".to_owned());
        }
        Ok(())
    }

    /// Whether the primary mouse button is down right now, swapped buttons
    /// honoured (`title_bar::windows_primary_held`).
    fn primary_held() -> bool {
        // SAFETY: plain reads of the system's metrics and key state.
        let swapped = unsafe { GetSystemMetrics(SM_SWAPBUTTON) } != 0;
        windows_primary_held(swapped, |key| unsafe { GetAsyncKeyState(key) })
    }

    /// What the page has said of its presses, and the request waiting for
    /// the window's loop. Locked only for a check, never across a drag: the
    /// move loop dispatches the page's reports while it runs.
    static PRESSES: Mutex<PagePresses> = Mutex::new(PagePresses::new());

    fn presses() -> MutexGuard<'static, PagePresses> {
        PRESSES.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// The shell's clocks now: the wall clock as `Date.now()` reads it, and
    /// a monotonic one counting from the first read.
    fn now() -> ShellNow {
        static START: OnceLock<Instant> = OnceLock::new();
        let start = *START.get_or_init(Instant::now);
        ShellNow {
            wall_ms: SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .map_or(f64::NAN, |since| since.as_secs_f64() * 1000.0),
            mono_ms: start.elapsed().as_secs_f64() * 1000.0,
        }
    }

    /// The page's report of a primary press or release (`window_press`).
    pub fn report_press(press: PagePress, down: bool) {
        presses().report(press, down);
    }

    /// The page's request to drag from `press`, which went down at
    /// `pressed_at`: nothing if it is already released or no longer the
    /// newest press (a quick click), or the button is up; otherwise the
    /// window drags once its loop handles the posted message, if that is
    /// all still so (`drag`).
    pub fn request_drag(hwnd: HWND, press: PagePress, pressed_at: f64) -> Result<(), String> {
        if !primary_held() || !presses().request(press, pressed_at, now()) {
            return Ok(());
        }
        let drag = messages()?.drag;
        // SAFETY: posting to the live main window from its own thread.
        if unsafe { PostMessageW(hwnd, drag, 0, 0) } == 0 {
            return Err("could not queue the window drag".to_owned());
        }
        Ok(())
    }

    /// Hands the held press to the system's caption move, as a press on a
    /// native title bar does: the pointer's screen position, packed signed
    /// as `MAKELPARAM` does, and the press's capture released first so the
    /// move loop gets the mouse. Snap, shake and dragging out of maximize
    /// are that loop's own.
    ///
    /// tao keeps a `dragging` flag for its own `drag_window`, only to post
    /// the window a `WM_LBUTTONUP` when the move ends (the loop swallows the
    /// real one). This press went down on the webview, never on tao's
    /// window, so tao counted no press to end and nothing is missing.
    fn drag(hwnd: HWND) {
        // The press may have ended, or a newer one begun, while the message
        // waited: the button being down says only that some press is held,
        // so the page's numbering decides which (`PagePresses::take`).
        let named = presses().take(now());
        if !named || !primary_held() {
            return;
        }
        let mut at = POINT { x: 0, y: 0 };
        // SAFETY: `at` is a live POINT; the rest acts on the live main
        // window from its own thread, inside its window procedure, where a
        // modal loop may run.
        unsafe {
            if GetCursorPos(&mut at) == 0 {
                return;
            }
            ReleaseCapture();
            SendMessageW(
                hwnd,
                WM_NCLBUTTONDOWN,
                HTCAPTION as WPARAM,
                point_lparam(at.x, at.y),
            );
        }
    }

    /// The page's request to move the window with the touch `press`, which
    /// went down at `pressed_at`: the window remembers where it is now and
    /// follows that touch's offsets (`touch_move`). The system's caption
    /// move is not used: it runs on the mouse's button and position, and a
    /// finger on the webview moves neither in a way it follows (tao #525,
    /// Tauri #4746). A maximized window stays put: a finger does not drag it
    /// out of maximize (a double tap restores it).
    pub fn start_touch_drag(hwnd: HWND, press: PagePress, pressed_at: f64) -> Result<(), String> {
        let mut rect = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        // SAFETY: `rect` is a live RECT; `hwnd` is the live main window.
        let (placed, maximized) =
            unsafe { (GetWindowRect(hwnd, &mut rect) != 0, IsZoomed(hwnd) != 0) };
        if !placed || maximized {
            return Ok(());
        }
        presses().touch_start(press, pressed_at, now(), (rect.left, rect.top));
        Ok(())
    }

    /// The page's offset for the touch `press`, or its end (`"lift"` at that
    /// offset, `"cancel"`): if it is the one moving the window, the window
    /// moves now, inside this command (`PagePresses::touch_move`,
    /// `touch_end`), so no move is left waiting to land after the finger's
    /// end or a newer press.
    pub fn touch_move(hwnd: HWND, press: PagePress, x: f64, y: f64, end: Option<&str>) {
        let spot = match end {
            None => presses().touch_move(press, x, y),
            Some(end) => presses().touch_end(press, (end == "lift").then_some((x, y))),
        };
        if let Some(spot) = spot {
            place(hwnd, spot);
        }
    }

    /// Puts the window's top-left corner at `x`, `y` on the screen.
    /// `SetWindowPos` runs no modal loop, so it may run inside a page's
    /// request; the press record is not locked meanwhile.
    fn place(hwnd: HWND, (x, y): (i32, i32)) {
        // SAFETY: moves the live main window from its own thread, keeping
        // its size, z-order and activation.
        unsafe {
            SetWindowPos(
                hwnd,
                std::ptr::null_mut(),
                x,
                y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
    }

    /// The page's request for the system menu at `client` (physical pixels
    /// in the window, or `None` for the pointer's position now): the spot in
    /// screen coordinates, packed into a posted message, so the menu opens
    /// from the window's loop after this call returns.
    pub fn request_menu(hwnd: HWND, client: Option<(i32, i32)>) -> Result<(), String> {
        let mut at = POINT { x: 0, y: 0 };
        // SAFETY: `at` is a live POINT; `hwnd` is the live main window.
        let placed = unsafe {
            match client {
                Some((x, y)) => {
                    at = POINT { x, y };
                    ClientToScreen(hwnd, &mut at) != 0
                }
                None => GetCursorPos(&mut at) != 0,
            }
        };
        if !placed {
            return Err("could not place the system menu".to_owned());
        }
        let menu = messages()?.menu;
        // SAFETY: posting to the live main window from its own thread.
        if unsafe { PostMessageW(hwnd, menu, 0, point_lparam(at.x, at.y)) } == 0 {
            return Err("could not queue the system menu".to_owned());
        }
        Ok(())
    }

    /// Shows the window's own system menu (`GetSystemMenu`) at `x`, `y` on
    /// the screen, its items on and off as Windows sets them for a native
    /// caption (`title_bar::system_menu_items`), and posts the picked
    /// command. Runs inside the window procedure, where its modal loop may.
    fn show_system_menu(hwnd: HWND, x: i32, y: i32) {
        // SAFETY: `hwnd` is the live main window; this runs on the thread
        // that owns it and its menu.
        unsafe {
            let menu = GetSystemMenu(hwnd, 0);
            if menu.is_null() {
                return;
            }
            let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
            let window = MenuWindow {
                maximized: IsZoomed(hwnd) != 0,
                resizable: style & WS_SIZEBOX != 0,
                minimizable: style & WS_MINIMIZEBOX != 0,
                maximizable: style & WS_MAXIMIZEBOX != 0,
            };
            for (command, on) in system_menu_items(window) {
                let id = match command {
                    SystemCommand::Restore => SC_RESTORE,
                    SystemCommand::Move => SC_MOVE,
                    SystemCommand::Size => SC_SIZE,
                    SystemCommand::Minimize => SC_MINIMIZE,
                    SystemCommand::Maximize => SC_MAXIMIZE,
                    SystemCommand::Close => SC_CLOSE,
                };
                EnableMenuItem(
                    menu,
                    id,
                    MF_BYCOMMAND | if on { MF_ENABLED } else { MF_GRAYED },
                );
            }
            let picked = TrackPopupMenu(
                menu,
                TPM_RETURNCMD | TPM_RIGHTBUTTON,
                x,
                y,
                0,
                hwnd,
                std::ptr::null(),
            );
            if picked > 0 {
                PostMessageW(hwnd, WM_SYSCOMMAND, picked as usize, 0);
            }
        }
    }

    /// The main window's subclass: the commands' private messages, then
    /// everything else on to tao.
    unsafe extern "system" fn subclass(
        hwnd: HWND,
        message: u32,
        wparam: WPARAM,
        lparam: LPARAM,
        _id: usize,
        _data: usize,
    ) -> LRESULT {
        if let Some(messages) = MESSAGES.get() {
            if message == messages.drag {
                drag(hwnd);
                return 0;
            }
            if message == messages.menu {
                let (x, y) = lparam_point(lparam);
                show_system_menu(hwnd, x, y);
                return 0;
            }
        }
        // SAFETY: the arguments are the message this subclass was handed.
        unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
    }
}

#[cfg(target_os = "macos")]
mod macos {
    use std::cell::RefCell;
    use std::ptr::NonNull;

    use block2::RcBlock;
    use dispatch2::DispatchQueue;
    use objc2::rc::{Retained, Weak};
    use objc2::runtime::AnyObject;
    use objc2::{MainThreadMarker, MainThreadOnly, Message};
    use objc2_app_kit::{
        NSBackingStoreType, NSEvent, NSEventMask, NSEventType, NSWindow, NSWindowButton,
        NSWindowStyleMask, NSWindowTitleVisibility,
    };
    use objc2_foundation::{NSPoint, NSRect, NSSize};

    use crate::title_bar::{
        ButtonMetrics, Clocks, PressId, PressTime, Presses, click_count_may_drag, drags_natively,
        press_time, primary_held,
    };

    thread_local! {
        /// The main window's current left press and its id, until its mouse-up.
        static PRESSES: RefCell<Presses<Retained<NSEvent>>> = const { RefCell::new(Presses::new()) };
        /// The local event monitor, kept for the app's lifetime.
        static MONITOR: RefCell<Option<Retained<AnyObject>>> = const { RefCell::new(None) };
        /// The main window, compared by identity: a window number may not
        /// exist yet before the window is first shown.
        static MAIN: RefCell<Option<Weak<NSWindow>>> = const { RefCell::new(None) };
    }

    fn main_window() -> Option<Retained<NSWindow>> {
        MAIN.with_borrow(|main| main.as_ref().and_then(Weak::load))
    }

    /// The main window `event` happened in, if it did.
    fn in_main_window(event: &NSEvent, mtm: MainThreadMarker) -> Option<Retained<NSWindow>> {
        let window = event.window(mtm)?;
        let main = main_window()?;
        std::ptr::eq(&*main, &*window).then_some(window)
    }

    /// Where `event` happened in `window`'s content view (which the webview
    /// fills), in points from its top-left corner.
    fn in_view(window: &NSWindow, event: &NSEvent) -> Option<(f64, f64)> {
        let content = window.contentView()?;
        let point = content.convertPoint_fromView(event.locationInWindow(), None);
        let y = if content.isFlipped() {
            point.y
        } else {
            content.bounds().size.height - point.y
        };
        Some((point.x, y))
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

    pub fn install_monitor(main_window: &NSWindow) -> Result<(), String> {
        let mtm = MainThreadMarker::new().ok_or("not on the main thread")?;
        MAIN.set(Some(Weak::new(main_window)));
        if MONITOR.with_borrow(Option::is_some) {
            return Ok(());
        }
        let handler = RcBlock::new(move |event: NonNull<NSEvent>| -> *mut NSEvent {
            // SAFETY: AppKit hands the monitor a live event.
            let seen = unsafe { event.as_ref() };
            match seen.r#type() {
                NSEventType::LeftMouseDown => match in_main_window(seen, mtm) {
                    Some(window) => press_down(&window, seen),
                    None => PRESSES.with_borrow_mut(Presses::up),
                },
                NSEventType::LeftMouseDragged => {
                    let again = in_main_window(seen, mtm)
                        .and_then(|_| PRESSES.with_borrow_mut(Presses::dragged));
                    if let Some(id) = again {
                        enqueue_drag(id);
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
    /// under a new id, dated on the monotonic clock with the wall clock's
    /// offset from it. The monitor sees it before
    /// the window does, so this holds for an inactive window's first press
    /// too, which never reaches the page (WKWebView declines the first
    /// mouse). The shell drags that one itself only in the traffic lights'
    /// room, which holds no control (`title_bar::drags_natively`); elsewhere
    /// an inactive window's first press only activates it.
    fn press_down(window: &NSWindow, press: &NSEvent) {
        let fullscreen = window.styleMask().contains(NSWindowStyleMask::FullScreen);
        let point = in_view(window, press).filter(|_| on_view(window, press));
        let drags = point.is_some() && click_count_may_drag(press.clickCount(), fullscreen);
        let id =
            PRESSES.with_borrow_mut(|presses| presses.down(press.retain(), dated(press), drags));
        let native = point.is_some_and(|(x, y)| drags_natively(window.isKeyWindow(), x, y));
        if native && PRESSES.with_borrow_mut(|presses| presses.start(id)) {
            enqueue_drag(id);
        }
    }

    /// The wall clock (`Date.now()`'s) and the system's uptime (the clock
    /// `NSEvent.timestamp` runs on), read together.
    fn clocks() -> Option<Clocks> {
        let wall_ms = std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .ok()?
            .as_secs_f64()
            * 1000.0;
        let uptime = objc2_foundation::NSProcessInfo::processInfo().systemUptime();
        Some(Clocks { wall_ms, uptime })
    }

    /// When `press` went down (`title_bar::press_time`).
    fn dated(press: &NSEvent) -> Option<PressTime> {
        press_time(clocks()?, press.timestamp())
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

    /// The page's request to drag from its press that went down at `at`:
    /// matched to the current press on the main queue, where the monitor
    /// keeps it, with the clocks as they read then, and dragged there.
    pub fn request_drag(at: f64) {
        DispatchQueue::main().exec_async(move || {
            let Some(now) = clocks() else {
                return;
            };
            if let Some(id) = PRESSES.with_borrow_mut(|presses| presses.claim(at, now)) {
                drag(id);
            }
        });
    }

    /// Drags press `id` once the current main-queue work (the event
    /// monitor's handler, say) has returned: the drag runs AppKit's own
    /// event loop, which must not start inside the monitor.
    fn enqueue_drag(id: PressId) {
        DispatchQueue::main().exec_async(move || drag(id));
    }

    /// Drags the main window with press `id`, if it is still the current,
    /// started press, held, on this window. Runs on the main queue.
    fn drag(id: PressId) {
        let Some(mtm) = MainThreadMarker::new() else {
            return;
        };
        let Some(window) = main_window() else {
            return;
        };
        // Cloned out first: the drag runs AppKit's loop, whose mouse-up
        // clears the press through the monitor.
        let Some(press) = PRESSES.with_borrow(|presses| presses.held(id).cloned()) else {
            return;
        };
        if !primary_held(NSEvent::pressedMouseButtons()) {
            return;
        }
        let same_window = press
            .window(mtm)
            .is_some_and(|pressed| std::ptr::eq(&*pressed, &*window));
        if same_window {
            window.performWindowDragWithEvent(&press);
        }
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
}
