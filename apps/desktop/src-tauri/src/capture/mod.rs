//! Window capture: a picture of another app's window, attached to the draft
//! (ADR-154).
//!
//! The shell owns everything the OS gates: the global shortcut, the capture
//! itself, the accessibility walk and the permission state. The view owns
//! where the result goes. A capture runs in three steps:
//!
//! 1. the shortcut fires (or, on Wayland only, `rein --capture-window`
//!    reaches the running app);
//!    the shell emits `started` so the view binds the draft and computer the
//!    capture is for, *before* anything can change in front;
//! 2. the window in front is captured on a worker thread, with its app name,
//!    title and (when asked) accessibility text, and only then is rein
//!    brought to the front, so it never covers what it captures;
//! 3. the shell emits `ready` (or `failed`), and the view takes the result
//!    with `window_capture_take` and `window_capture_image`.
//!
//! Off by default. Nothing is registered and no capture is accepted until
//! the person turns it on in Settings → Window capture. Consent is checked
//! when a capture starts *and* when it ends (`lifecycle::Gate`): turning
//! capture off drops a capture in flight and the one waiting to be taken,
//! and turning app text off drops its text.

pub mod image;
pub mod lifecycle;
mod reader;
mod select;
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
use tauri::{AppHandle, Emitter, EventTarget, Manager, State};

use crate::diagnostics;
use lifecycle::{Gate, Keep, Revoked, Ticket};
use settings::{CaptureSettings, Os, ShortcutProblem};
use text::AppText;

/// The event the view listens on.
pub const EVENT: &str = "rein://window-capture";
/// Sent when what Settings shows changed on its own (the portal answered).
pub const STATUS_EVENT: &str = "rein://window-capture-status";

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
    /// Capture was turned off while this one ran; nothing was kept.
    TurnedOff,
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

pub use lifecycle::ShortcutError;

/// Everything Settings shows.
#[derive(Clone, Debug, Serialize)]
pub struct CaptureStatus {
    pub platform: Platform,
    /// Whether this computer can capture at all (false on X11).
    pub supported: bool,
    pub settings: CaptureSettings,
    pub registrar: ShortcutRegistrar,
    pub shortcut_error: Option<ShortcutError>,
    /// An earlier shortcut could not be released: it does nothing, but the
    /// OS may keep its keys until rein restarts. Reported on its own, beside
    /// any `shortcut_error`, and while capture is off too.
    pub shortcut_stuck: bool,
    /// Wayland: where the desktop's binding stands, and the keys it bound,
    /// which may differ from the ones rein offered. None elsewhere, and
    /// while capture is off or the portal said no.
    pub portal: Option<PortalBinding>,
    pub screen_recording: Permission,
    pub accessibility: Permission,
}

/// The GlobalShortcuts portal's binding, as Settings and the Shortcuts
/// dialog show it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(tag = "state", rename_all = "snake_case")]
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
pub enum PortalBinding {
    /// Asked; the desktop has not answered yet. Nothing is live.
    Pending,
    /// Bound. `trigger` is the desktop's own description; `chord` the keys
    /// it names in rein's form, when they are keys rein's commands could
    /// use; `verified` is false when rein could not read the description.
    Bound {
        trigger: String,
        chord: Option<String>,
        verified: bool,
    },
}

impl PortalBinding {
    #[cfg_attr(not(target_os = "linux"), allow(dead_code))]
    fn bound(trigger: String, chord: &lifecycle::Effective) -> Self {
        let (chord, verified) = match chord {
            lifecycle::Effective::Chord(chord) => (Some(chord.clone()), true),
            lifecycle::Effective::Outside => (None, true),
            lifecycle::Effective::Unknown => (None, false),
        };
        Self::Bound {
            trigger,
            chord,
            verified,
        }
    }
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
    Started {
        id: u64,
    },
    Ready {
        id: u64,
    },
    Failed {
        id: u64,
        error: CaptureError,
    },
    /// The person took consent back: `capture` drops every capture waiting
    /// in the view; `text` drops app text it holds.
    Revoked {
        capture: bool,
        text: bool,
    },
}

struct Finished {
    id: u64,
    capture: RawCapture,
}

/// The saved choices and the consent they give, changed together.
#[derive(Default)]
struct Consent {
    settings: CaptureSettings,
    gate: Gate,
}

/// The shell's capture state.
#[derive(Default)]
pub struct CaptureState {
    consent: Mutex<Consent>,
    /// The portal keeps its own answer on Linux.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    shortcut_error: Mutex<lifecycle::ShortcutReport>,
    /// The chord held with the OS, and any it could not release.
    #[cfg(any(target_os = "macos", windows))]
    slot: Mutex<lifecycle::ShortcutSlot>,
    /// The registration whose callbacks may capture; read without a lock,
    /// since the OS calls back on the main thread.
    #[cfg_attr(target_os = "linux", allow(dead_code))]
    live_shortcut: AtomicU64,
    busy: AtomicBool,
    next_id: AtomicU64,
    finished: Mutex<Option<Finished>>,
    #[cfg(target_os = "linux")]
    portal: linux::PortalShortcut,
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex.lock().unwrap_or_else(PoisonError::into_inner)
}

/// Releases `busy` however the capture ends, even by a panic.
struct BusyGuard(AppHandle);

impl Drop for BusyGuard {
    fn drop(&mut self) {
        self.0
            .state::<CaptureState>()
            .busy
            .store(false, Ordering::Release);
    }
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
    {
        let mut consent = lock(&state.consent);
        consent.gate = Gate::new(&saved);
        consent.settings = saved.clone();
    }
    if saved.enabled {
        diagnostics::info("window capture is on");
        apply_shortcut(app, &saved, None);
    }
}

/// Registers the shortcut for `settings`, replacing any earlier one, and
/// records whether that worked. `label` is the portal's description of it.
fn apply_shortcut(app: &AppHandle, settings: &CaptureSettings, label: Option<String>) {
    let state = app.state::<CaptureState>();
    let report = if settings.enabled && platform::supported() {
        register(app, &state, settings, label)
    } else {
        unregister(app, &state)
    };
    *lock(&state.shortcut_error) = report;
}

/// The global-shortcut plugin, as the shortcut slot drives it.
#[cfg(any(target_os = "macos", windows))]
struct OsRegistrar<'a>(&'a AppHandle);

#[cfg(any(target_os = "macos", windows))]
impl lifecycle::Registrar for OsRegistrar<'_> {
    type Error = tauri_plugin_global_shortcut::Error;

    fn register(&mut self, accelerator: &str, generation: u64) -> Result<(), Self::Error> {
        use tauri_plugin_global_shortcut::{GlobalShortcutExt, ShortcutState};
        self.0
            .global_shortcut()
            .on_shortcut(accelerator, move |app, _shortcut, event| {
                let live = app
                    .state::<CaptureState>()
                    .live_shortcut
                    .load(Ordering::Acquire);
                // A registration rein has replaced or dropped does nothing.
                if event.state == ShortcutState::Pressed && live == generation {
                    trigger(app);
                }
            })
    }

    fn unregister(&mut self, accelerator: &str) -> Result<(), Self::Error> {
        use tauri_plugin_global_shortcut::GlobalShortcutExt;
        self.0.global_shortcut().unregister(accelerator)
    }

    fn keeps_failed(&self) -> bool {
        // global-hotkey 0.8.0's macOS unregister removes its handle before
        // asking the OS; Windows keeps it until UnregisterHotKey works.
        cfg!(not(target_os = "macos"))
    }
}

#[cfg(any(target_os = "macos", windows))]
fn hold(app: &AppHandle, state: &CaptureState, want: Option<&str>) -> lifecycle::ShortcutReport {
    let mut slot = lock(&state.slot);
    // Nothing may capture while the slot changes hands.
    state.live_shortcut.store(0, Ordering::Release);
    let applied = slot.apply(want, &mut OsRegistrar(app));
    state
        .live_shortcut
        .store(slot.live_generation(), Ordering::Release);
    for problem in &applied.problems {
        diagnostics::warn(&format!("window capture shortcut: {problem}"));
    }
    lifecycle::ShortcutReport::of(&applied)
}

#[cfg(any(target_os = "macos", windows))]
fn register(
    app: &AppHandle,
    state: &CaptureState,
    settings: &CaptureSettings,
    _label: Option<String>,
) -> lifecycle::ShortcutReport {
    let Ok(chord) = settings::parse_shortcut(&settings.shortcut, Os::current()) else {
        // `sanitized` keeps saved settings valid; nothing to register.
        let released = hold(app, state, None);
        return lifecycle::ShortcutReport {
            error: Some(ShortcutError::Taken),
            ..released
        };
    };
    hold(app, state, Some(&settings::accelerator(&chord)))
}

#[cfg(any(target_os = "macos", windows))]
fn unregister(app: &AppHandle, state: &CaptureState) -> lifecycle::ShortcutReport {
    hold(app, state, None)
}

#[cfg(target_os = "linux")]
fn register(
    app: &AppHandle,
    state: &CaptureState,
    settings: &CaptureSettings,
    label: Option<String>,
) -> lifecycle::ShortcutReport {
    let Ok(chord) = settings::parse_shortcut(&settings.shortcut, Os::Linux) else {
        state.portal.close(app);
        return lifecycle::ShortcutReport::default();
    };
    state
        .portal
        .bind(app, settings::portal_trigger(&chord), label);
    // The portal answers later; `status` reports what it said.
    lifecycle::ShortcutReport::default()
}

#[cfg(target_os = "linux")]
fn unregister(app: &AppHandle, state: &CaptureState) -> lifecycle::ShortcutReport {
    state.portal.close(app);
    lifecycle::ShortcutReport::default()
}

/// Tells Settings and the Shortcuts dialog to read the status again.
#[cfg_attr(not(target_os = "linux"), allow(dead_code))]
fn status_changed(app: &AppHandle) {
    // To the main view by label: once the built-in browser adds a child
    // webview, `get_webview_window("main")` finds nothing (see main_view).
    let _ = app.emit_to(
        EventTarget::webview(crate::main_view::MAIN),
        STATUS_EVENT,
        (),
    );
}

fn emit(app: &AppHandle, event: CaptureEvent) {
    let _ = app.emit_to(EventTarget::webview(crate::main_view::MAIN), EVENT, event);
}

/// Starts a capture of the window in front, unless capture is off or one
/// is already running. Called by the shortcut and, on Wayland, by a second
/// launch with [`lifecycle::CAPTURE_FLAG`].
pub fn trigger(app: &AppHandle) {
    let state = app.state::<CaptureState>();
    let Some(ticket) = lock(&state.consent).gate.begin() else {
        return;
    };
    if state.busy.swap(true, Ordering::AcqRel) {
        return;
    }
    // Moved into the worker; dropped (releasing `busy`) on every way out,
    // including a worker that never starts.
    let busy = BusyGuard(app.clone());
    let id = state.next_id.fetch_add(1, Ordering::Relaxed) + 1;
    emit(app, CaptureEvent::Started { id });
    let handle = app.clone();
    let spawned = std::thread::Builder::new()
        .name("rein-capture".to_owned())
        .spawn(move || {
            let _busy = busy;
            let result = platform::capture(ticket.include_text);
            finish(&handle, id, ticket, result);
        });
    if let Err(error) = spawned {
        diagnostics::warn(&format!("could not start a window capture: {error}"));
        emit(
            app,
            CaptureEvent::Failed {
                id,
                error: CaptureError::Failed,
            },
        );
    }
}

fn finish(app: &AppHandle, id: u64, ticket: Ticket, result: Result<RawCapture, CaptureError>) {
    let state = app.state::<CaptureState>();
    match result {
        Ok(mut capture) => {
            // Consent is read again now: what was turned off while the
            // capture ran is not kept.
            let keep = lock(&state.consent).gate.keep(ticket);
            match keep {
                Keep::Nothing => {
                    emit(
                        app,
                        CaptureEvent::Failed {
                            id,
                            error: CaptureError::TurnedOff,
                        },
                    );
                    return;
                }
                Keep::Picture { text } => {
                    if !text {
                        capture.app_text = TextOutcome::Off;
                    }
                }
            }
            *lock(&state.finished) = Some(Finished { id, capture });
            // Only now, with the picture taken, does rein come to the front.
            crate::tray::show_main(app);
            emit(app, CaptureEvent::Ready { id });
        }
        // Closing the desktop's picker leaves the person where they were.
        Err(CaptureError::Cancelled) => emit(
            app,
            CaptureEvent::Failed {
                id,
                error: CaptureError::Cancelled,
            },
        ),
        Err(error) => {
            crate::tray::show_main(app);
            emit(app, CaptureEvent::Failed { id, error });
        }
    }
}

fn status_of(state: &CaptureState) -> CaptureStatus {
    let settings = lock(&state.consent).settings.clone();
    #[cfg(target_os = "linux")]
    let shortcut_stuck = false;
    #[cfg(target_os = "linux")]
    let (shortcut_error, portal) = match state.portal.state() {
        _ if !settings.enabled => (None, None),
        lifecycle::PortalState::Bound { trigger, chord } => {
            (None, Some(PortalBinding::bound(trigger, &chord)))
        }
        lifecycle::PortalState::Pending => (None, Some(PortalBinding::Pending)),
        lifecycle::PortalState::Declined => (Some(ShortcutError::Declined), None),
        lifecycle::PortalState::Unavailable => (Some(ShortcutError::PortalUnavailable), None),
        lifecycle::PortalState::Idle => (None, None),
    };
    #[cfg(not(target_os = "linux"))]
    let (shortcut_error, shortcut_stuck, portal) = {
        let report = *lock(&state.shortcut_error);
        (report.error, report.stuck, None)
    };
    CaptureStatus {
        platform: platform::platform(),
        supported: platform::supported(),
        registrar: platform::registrar(),
        shortcut_error,
        shortcut_stuck,
        portal,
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

/// Why `window_capture_set` refused or failed. The view words each one.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(untagged)]
pub enum SetError {
    Shortcut(ShortcutProblem),
    Failure(SetFailure),
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum SetFailure {
    /// The choices could not be written. Anything that took consent back
    /// still applies now; anything that gave more does not.
    SaveFailed,
}

/// Runs with `next`: records it, drops what it took back, tells the view,
/// and registers (or drops) the shortcut.
fn apply_settings(app: &AppHandle, next: CaptureSettings, label: Option<String>) {
    let state = app.state::<CaptureState>();
    let revoked = {
        let mut consent = lock(&state.consent);
        consent.settings = next.clone();
        consent.gate.update(&next)
    };
    drop_revoked(&state, revoked);
    if revoked.capture || revoked.text {
        emit(
            app,
            CaptureEvent::Revoked {
                capture: revoked.capture,
                text: revoked.text,
            },
        );
    }
    apply_shortcut(app, &next, label);
}

/// The capture waiting to be taken loses what was taken back.
fn drop_revoked(state: &CaptureState, revoked: Revoked) {
    let mut finished = lock(&state.finished);
    if revoked.capture {
        *finished = None;
    } else if revoked.text {
        if let Some(finished) = finished.as_mut() {
            finished.capture.app_text = TextOutcome::Off;
        }
    }
}

/// Saves the person's choices and registers (or drops) the shortcut.
/// `label` is the localized description the Wayland portal shows. A save
/// that fails is an error, never a success: turning something off still
/// applies at once, turning something on waits for a save that works.
#[tauri::command]
pub fn window_capture_set(
    app: AppHandle,
    state: State<'_, CaptureState>,
    settings: CaptureSettings,
    label: Option<String>,
) -> Result<CaptureStatus, SetError> {
    settings::parse_shortcut(&settings.shortcut, Os::current()).map_err(SetError::Shortcut)?;
    let next = settings::sanitized(settings, Os::current());
    let saved = match file_path(&app) {
        Some(path) => match settings::write_to(&path, &next) {
            Ok(()) => true,
            Err(error) => {
                diagnostics::warn(&error);
                false
            }
        },
        None => {
            diagnostics::warn("window capture: no configuration folder to save in");
            false
        }
    };
    let current = lock(&state.consent).settings.clone();
    let effective = lifecycle::after_save(&current, &next, saved);
    let label = label
        .as_deref()
        .and_then(text::clean_label)
        .filter(|_| effective.enabled);
    apply_settings(&app, effective, label);
    if saved {
        Ok(status_of(&state))
    } else {
        Err(SetError::Failure(SetFailure::SaveFailed))
    }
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

/// Whether a second launch's arguments ask for a capture: only the exact
/// `rein --capture-window`, and only on Wayland (`lifecycle::wants_capture`).
pub fn wants_capture(argv: &[String]) -> bool {
    lifecycle::wants_capture(
        argv,
        Os::current(),
        platform::platform() == Platform::Wayland,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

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
        assert_eq!(
            serde_json::to_value(CaptureEvent::Revoked {
                capture: false,
                text: true
            })
            .unwrap(),
            serde_json::json!({"phase": "revoked", "capture": false, "text": true})
        );
        assert_eq!(
            serde_json::to_value(SetError::Shortcut(ShortcutProblem::Malformed)).unwrap(),
            serde_json::json!("malformed")
        );
        assert_eq!(
            serde_json::to_value(SetError::Failure(SetFailure::SaveFailed)).unwrap(),
            serde_json::json!("save_failed")
        );
        assert_eq!(
            serde_json::to_value(PortalBinding::Pending).unwrap(),
            serde_json::json!({"state": "pending"})
        );
        assert_eq!(
            serde_json::to_value(PortalBinding::bound(
                "Ctrl+Alt+M".to_owned(),
                &lifecycle::Effective::Chord("mod+alt+m".to_owned())
            ))
            .unwrap(),
            serde_json::json!({"state": "bound", "trigger": "Ctrl+Alt+M", "chord": "mod+alt+m", "verified": true})
        );
        assert_eq!(
            serde_json::to_value(PortalBinding::bound(
                "Print".to_owned(),
                &lifecycle::Effective::Unknown
            ))
            .unwrap(),
            serde_json::json!({"state": "bound", "trigger": "Print", "chord": null, "verified": false})
        );
    }
}
