//! Window capture: a picture of another app's window, attached to the draft
//! (ADR-154).
//!
//! The shell owns everything the OS gates: the global shortcut, the capture
//! itself, the accessibility walk and the permission state. The view owns
//! where the result goes. A capture runs in three steps:
//!
//! 1. the shortcut fires (or `rein --capture-window` reaches the running app);
//!    the shell emits `started` so the view binds the draft and computer the
//!    capture is for, *before* anything can change in front;
//! 2. the window in front is captured on a worker thread, with its app name,
//!    title and (when asked) accessibility text, and only then is rein
//!    brought to the front, so it never covers what it captures;
//! 3. the shell emits `ready` (or `failed`), and the view takes the result
//!    with `window_capture_take` and `window_capture_image`.
//!
//! Off by default. Nothing is registered and no capture is accepted until
//! the person turns it on in Settings → Window capture.

pub mod image;
pub mod settings;
pub mod text;

#[cfg(target_os = "linux")]
mod linux;
#[cfg(target_os = "macos")]
mod macos;
#[cfg(windows)]
mod windows;

#[cfg(target_os = "linux")]
use linux as platform;
#[cfg(target_os = "macos")]
use macos as platform;
#[cfg(windows)]
use windows as platform;

use std::path::PathBuf;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};

use serde::{Deserialize, Serialize};
use tauri::{AppHandle, Emitter, Manager, State};

use crate::diagnostics;
use settings::{CaptureSettings, Os, ShortcutProblem};
use text::AppText;

/// The event the view listens on.
pub const EVENT: &str = "rein://window-capture";
/// The command-line flag a second launch passes to capture (for a desktop
/// shortcut on Wayland desktops without the GlobalShortcuts portal).
pub const CAPTURE_FLAG: &str = "--capture-window";

/// What happened to the app text.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[allow(dead_code)] // NotPermitted is macOS-only.
pub enum TextOutcome {
    /// The person did not ask for it.
    Off,
    Included(AppText),
    /// macOS: Accessibility is not allowed for rein.
    NotPermitted,
    /// The window exposes nothing, the platform has no reader, or the read
    /// failed or took too long before producing anything.
    Unavailable,
}

/// One finished capture, before the view takes it.
pub struct RawCapture {
    pub png: Vec<u8>,
    pub app_name: Option<String>,
    pub window_title: Option<String>,
    pub app_text: TextOutcome,
}

/// Why a capture produced nothing. The view words each one.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
// Each platform builds only the variants it can produce.
#[allow(dead_code)]
pub enum CaptureError {
    /// rein itself was in front: switch to the window first.
    OwnWindow,
    /// No window was in front.
    NoWindow,
    /// macOS: Screen Recording is not allowed for rein.
    ScreenPermission,
    /// The person closed the picker (Wayland).
    Cancelled,
    /// X11, an old macOS, or a desktop with no screenshot portal.
    Unsupported,
    /// Anything else; the detail went to the log.
    Failed,
}

/// Where a platform stands, for Settings.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
// Each platform builds only the variants it can produce.
#[allow(dead_code)]
pub enum Platform {
    Macos,
    Windows,
    Wayland,
    X11,
}

/// A permission's state on this computer.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
// Each platform builds only the variants it can produce.
#[allow(dead_code)]
pub enum Permission {
    Granted,
    Denied,
    /// This platform asks for nothing.
    NotNeeded,
}

/// Which permission a request or a System Settings link is for.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum PermissionKind {
    ScreenRecording,
    Accessibility,
}

/// How the shortcut is registered on this platform.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
// Each platform builds only the variants it can produce.
#[allow(dead_code)]
pub enum ShortcutRegistrar {
    /// The OS hot-key API (macOS, Windows).
    System,
    /// The Wayland GlobalShortcuts portal; the desktop may confirm or change it.
    Portal,
    /// None: bind a desktop shortcut to `rein --capture-window` instead.
    None,
}

/// Why the shortcut is not active although capture is on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
// Each platform builds only the variants it can produce.
#[allow(dead_code)]
pub enum ShortcutError {
    /// Another app or the system already holds the chord.
    Taken,
    /// The desktop has no GlobalShortcuts portal, or refused the binding.
    PortalUnavailable,
}

/// Everything Settings shows.
#[derive(Clone, Debug, Serialize)]
pub struct CaptureStatus {
    pub platform: Platform,
    /// Whether this computer can capture at all (false on X11 and before
    /// macOS 12.3).
    pub supported: bool,
    pub settings: CaptureSettings,
    pub registrar: ShortcutRegistrar,
    pub shortcut_error: Option<ShortcutError>,
    pub screen_recording: Permission,
    pub accessibility: Permission,
}

/// What `window_capture_take` hands the view.
#[derive(Clone, Debug, Serialize)]
pub struct CaptureResult {
    pub id: u64,
    pub app_name: Option<String>,
    pub window_title: Option<String>,
    pub app_text: TextOutcome,
    pub image_bytes: usize,
}

#[derive(Clone, Debug, Serialize)]
#[serde(tag = "phase", rename_all = "snake_case")]
enum CaptureEvent {
    Started { id: u64 },
    Ready { id: u64 },
    Failed { id: u64, error: CaptureError },
}

struct Finished {
    id: u64,
    capture: RawCapture,
}

/// The shell's capture state.
#[derive(Default)]
pub struct CaptureState {
    settings: Mutex<CaptureSettings>,
    /// The portal keeps its own answer on Linux.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    shortcut_error: Mutex<Option<ShortcutError>>,
    /// The accelerator registered with the OS, to unregister it later.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    registered: Mutex<Option<String>>,
    busy: AtomicBool,
    next_id: AtomicU64,
    finished: Mutex<Option<Finished>>,
    #[cfg(target_os = "linux")]
    portal: linux::PortalShortcut,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

fn file_path(app: &AppHandle) -> Option<PathBuf> {
    app.path()
        .app_config_dir()
        .ok()
        .map(|directory| directory.join(settings::FILE_NAME))
}

/// Reads the saved choices and registers the shortcut when capture is on.
pub fn init(app: &AppHandle) {
    let saved = file_path(app)
        .map(|path| settings::read_from(&path, Os::current()))
        .unwrap_or_default();
    let state = app.state::<CaptureState>();
    *lock(&state.settings) = saved.clone();
    if saved.enabled {
        diagnostics::info("window capture is on");
        apply_shortcut(app, &saved, None);
    }
}

/// Registers the shortcut for `settings`, replacing any earlier one, and
/// records whether that worked. `label` is the portal's description of it.
fn apply_shortcut(app: &AppHandle, settings: &CaptureSettings, label: Option<String>) {
    let state = app.state::<CaptureState>();
    let error = if settings.enabled && platform::supported() {
        register(app, &state, settings, label)
    } else {
        unregister(app, &state);
        None
    };
    *lock(&state.shortcut_error) = error;
}

#[cfg(any(target_os = "macos", windows))]
fn register(
    app: &AppHandle,
    state: &CaptureState,
    settings: &CaptureSettings,
    _label: Option<String>,
) -> Option<ShortcutError> {
    use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};

    let Ok(chord) = settings::parse_shortcut(&settings.shortcut, Os::current()) else {
        // `sanitized` keeps saved settings valid; nothing to register.
        return Some(ShortcutError::Taken);
    };
    let accelerator = settings::accelerator(&chord);
    let mut registered = lock(&state.registered);
    if registered.as_deref() == Some(accelerator.as_str()) {
        return None;
    }
    if let Some(previous) = registered.take() {
        let _ = app.global_shortcut().unregister(previous.as_str());
    }
    match app
        .global_shortcut()
        .on_shortcut(accelerator.as_str(), |app, _shortcut, event| {
            if event.state == ShortcutState::Pressed {
                trigger(app);
            }
        }) {
        Ok(()) => {
            *registered = Some(accelerator);
            None
        }
        Err(error) => {
            diagnostics::warn(&format!(
                "could not register the window capture shortcut: {error}"
            ));
            Some(ShortcutError::Taken)
        }
    }
}

#[cfg(any(target_os = "macos", windows))]
fn unregister(app: &AppHandle, state: &CaptureState) {
    use tauri_plugin_global_shortcut::GlobalShortcutExt;
    if let Some(previous) = lock(&state.registered).take() {
        let _ = app.global_shortcut().unregister(previous.as_str());
    }
}

#[cfg(target_os = "linux")]
fn register(
    app: &AppHandle,
    state: &CaptureState,
    settings: &CaptureSettings,
    label: Option<String>,
) -> Option<ShortcutError> {
    let chord = settings::parse_shortcut(&settings.shortcut, Os::Linux).ok()?;
    state
        .portal
        .bind(app, settings::portal_trigger(&chord), label);
    // The portal answers later; `status` reports what it said.
    None
}

#[cfg(target_os = "linux")]
fn unregister(_app: &AppHandle, state: &CaptureState) {
    state.portal.close();
}

fn emit(app: &AppHandle, event: CaptureEvent) {
    if let Some(window) = app.get_webview_window("main") {
        let _ = window.emit(EVENT, event);
    }
}

/// Starts a capture of the window in front, unless capture is off or one
/// is already running. Called by the shortcut and by a second launch with
/// [`CAPTURE_FLAG`].
pub fn trigger(app: &AppHandle) {
    let state = app.state::<CaptureState>();
    let include_text = {
        let settings = lock(&state.settings);
        if !settings.enabled {
            return;
        }
        settings.include_app_text
    };
    if state.busy.swap(true, Ordering::AcqRel) {
        return;
    }
    let id = state.next_id.fetch_add(1, Ordering::Relaxed) + 1;
    emit(app, CaptureEvent::Started { id });
    let handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("rein-capture".to_owned())
        .spawn(move || {
            let result = platform::capture(include_text);
            finish(&handle, id, result);
        });
    if let Err(error) = spawned {
        diagnostics::warn(&format!("could not start a window capture: {error}"));
        finish(app, id, Err(CaptureError::Failed));
    }
}

fn finish(app: &AppHandle, id: u64, result: Result<RawCapture, CaptureError>) {
    let state = app.state::<CaptureState>();
    // Only now, with the picture taken, does rein come to the front.
    crate::tray::show_main(app);
    match result {
        Ok(capture) => {
            *lock(&state.finished) = Some(Finished { id, capture });
            emit(app, CaptureEvent::Ready { id });
        }
        Err(error) => emit(app, CaptureEvent::Failed { id, error }),
    }
    state.busy.store(false, Ordering::Release);
}

fn status_of(state: &CaptureState) -> CaptureStatus {
    let settings = lock(&state.settings).clone();
    #[cfg(target_os = "linux")]
    let shortcut_error = if settings.enabled {
        state.portal.error()
    } else {
        None
    };
    #[cfg(not(target_os = "linux"))]
    let shortcut_error = *lock(&state.shortcut_error);
    CaptureStatus {
        platform: platform::platform(),
        supported: platform::supported(),
        registrar: platform::registrar(),
        shortcut_error,
        screen_recording: platform::screen_recording(),
        accessibility: platform::accessibility(),
        settings,
    }
}

/// Settings → Window capture: everything it shows.
#[tauri::command]
pub fn window_capture_status(state: State<'_, CaptureState>) -> CaptureStatus {
    status_of(&state)
}

/// Saves the person's choices and registers (or drops) the shortcut.
/// `label` is the localized description the Wayland portal shows.
#[tauri::command]
pub fn window_capture_set(
    app: AppHandle,
    state: State<'_, CaptureState>,
    settings: CaptureSettings,
    label: Option<String>,
) -> Result<CaptureStatus, ShortcutProblem> {
    settings::parse_shortcut(&settings.shortcut, Os::current())?;
    let next = settings::sanitized(settings, Os::current());
    if let Some(path) = file_path(&app) {
        if let Err(error) = settings::write_to(&path, &next) {
            diagnostics::warn(&error);
        }
    }
    *lock(&state.settings) = next.clone();
    let label = label
        .as_deref()
        .and_then(text::clean_label)
        .filter(|_| next.enabled);
    apply_shortcut(&app, &next, label);
    Ok(status_of(&state))
}

/// Asks macOS for a permission (its own prompt, once); elsewhere a no-op.
#[tauri::command]
pub fn window_capture_request(
    state: State<'_, CaptureState>,
    kind: PermissionKind,
) -> CaptureStatus {
    platform::request(kind);
    status_of(&state)
}

/// Opens the System Settings pane for a permission (macOS only).
#[tauri::command]
pub fn window_capture_open_settings(app: AppHandle, kind: PermissionKind) -> Result<(), String> {
    let Some(url) = platform::settings_url(kind) else {
        return Err("this platform has no permission settings".to_owned());
    };
    use tauri_plugin_opener::OpenerExt;
    app.opener()
        .open_url(url, None::<&str>)
        .map_err(|error| format!("could not open System Settings: {error}"))
}

/// The finished capture `id`'s labels and text; its image stays for
/// `window_capture_image`. None when a newer capture replaced it.
#[tauri::command]
pub fn window_capture_take(state: State<'_, CaptureState>, id: u64) -> Option<CaptureResult> {
    let finished = lock(&state.finished);
    let finished = finished.as_ref().filter(|finished| finished.id == id)?;
    let capture = &finished.capture;
    Some(CaptureResult {
        id,
        app_name: capture.app_name.clone(),
        window_title: capture.window_title.clone(),
        app_text: capture.app_text.clone(),
        image_bytes: capture.png.len(),
    })
}

/// The finished capture `id`'s PNG, handed over once.
#[tauri::command]
pub fn window_capture_image(
    state: State<'_, CaptureState>,
    id: u64,
) -> Result<tauri::ipc::Response, String> {
    let mut finished = lock(&state.finished);
    if finished.as_ref().map(|finished| finished.id) != Some(id) {
        return Err("this capture is gone".to_owned());
    }
    let taken = finished.take().map(|finished| finished.capture.png);
    Ok(tauri::ipc::Response::new(taken.unwrap_or_default()))
}

/// Whether a second launch's arguments ask for a capture.
pub fn wants_capture(argv: &[String]) -> bool {
    argv.iter().skip(1).any(|argument| argument == CAPTURE_FLAG)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn only_the_exact_flag_after_the_binary_asks_for_a_capture() {
        let argv = |items: &[&str]| items.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert!(wants_capture(&argv(&["rein", "--capture-window"])));
        assert!(!wants_capture(&argv(&["--capture-window"])));
        assert!(!wants_capture(&argv(&["rein", "--capture-window=1"])));
        assert!(!wants_capture(&argv(&["rein", "rein://capture-window"])));
    }

    #[test]
    fn events_and_outcomes_have_the_shape_the_view_reads() {
        let started = serde_json::to_value(CaptureEvent::Started { id: 3 }).unwrap();
        assert_eq!(started, serde_json::json!({"phase": "started", "id": 3}));
        let failed = serde_json::to_value(CaptureEvent::Failed {
            id: 4,
            error: CaptureError::OwnWindow,
        })
        .unwrap();
        assert_eq!(
            failed,
            serde_json::json!({"phase": "failed", "id": 4, "error": "own_window"})
        );
        let included = serde_json::to_value(TextOutcome::Included(AppText {
            text: "Hi".to_owned(),
            truncated: true,
            timed_out: false,
        }))
        .unwrap();
        assert_eq!(
            included,
            serde_json::json!({"state": "included", "text": "Hi", "truncated": true, "timed_out": false})
        );
        assert_eq!(
            serde_json::to_value(TextOutcome::NotPermitted).unwrap(),
            serde_json::json!({"state": "not_permitted"})
        );
    }
}
