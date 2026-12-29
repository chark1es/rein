//! rein mobile shell.
//!
//! Same contract as the desktop shell (ADR-001): a thin Tauri layer over the
//! shared React bundle. Product behaviour stays behind the daemon's WebSocket
//! protocol; the native side only owns what a WebView cannot do:
//!
//! - `secret_get` / `secret_set` / `secret_delete`: Android Keystore- and iOS
//!   Keychain-backed storage for the daemon pairing token (ADR-016);
//! - `deep_link_current`: the `rein://` URLs that cold-started the app, so the
//!   UI's mobile boot adapter (`apps/ui/src/lib/platform/mobile.ts`) can act on
//!   a pairing link (`rein://connect?daemon=…&token=…`, `rein://pair?…`), open
//!   a thread, and forward the OIDC callback;
//! - QR scanning through the barcode-scanner plugin (called by the UI);
//! - `share_text` / `share_file`: the system share sheet for a reply
//!   (ADR-118) or a picture (`share_file`, ADR-260);
//! - `shared_*`: what other Android apps shared into rein (`share_inbox`,
//!   ADR-270);
//! - `glance_status` / `glance_sync`: the iPhone's widget and Live Activity
//!   (ADR-118);
//! - `home_widgets_status` / `home_widgets_sync`: the widgets agents keep for
//!   the home screen, on both phones (ADR-276);
//! - the Android back button: MainActivity asks the page to go back and leaves
//!   the app only when there is nowhere to go (ADR-260, ADR-288);
//! - over-the-air interface updates (`ota`, ADR-120): a signed newer build of
//!   the web interface is downloaded and served from the next start, with the
//!   built-in one as the fallback.
//!
//! The daemon itself does not run on the phone; the app connects to a daemon on
//! another host over ws/wss. `scripts/mobile-android.sh` wires up the emulator.

#[cfg(any(target_os = "android", target_os = "ios"))]
use tauri::Manager;
#[cfg(any(target_os = "android", target_os = "ios"))]
use tauri::plugin::PluginHandle;

mod device_info;
mod ota;
/// Local forwards for preview tunnels (ADR-158), the same code as the desktop's.
#[path = "../../../desktop/src-tauri/src/port_forward.rs"]
mod port_forward;
mod preview;
mod share_file;
mod share_inbox;

use std::sync::Arc;

#[cfg(target_os = "ios")]
tauri::ios_plugin_binding!(init_plugin_rein_secret_store);
#[cfg(target_os = "ios")]
tauri::ios_plugin_binding!(init_plugin_rein_push);
#[cfg(target_os = "ios")]
tauri::ios_plugin_binding!(init_plugin_rein_share);
#[cfg(target_os = "ios")]
tauri::ios_plugin_binding!(init_plugin_rein_glance);

/// The DOM event the UI's client treats as a wake (`APP_RESUMED_EVENT` in
/// `apps/ui/src/lib/client/client.ts`), with how long the app was away.
///
/// `pausedMs` is null when the shell does not know, such as the launch's own
/// resume. The client then resumes in full, as it always did. A known short
/// trip (the photo picker, a permission dialog, the sign-in browser, a code
/// copied from another app) only gets a cheap liveness check instead of a
/// replacement dial to every computer (ADR-221). iOS reports it too: leaving
/// the app starts a short background task (`ReinAppLife.swift`), so a trip
/// of a few seconds no longer suspends the app; if the sockets died anyway,
/// the liveness check finds out and reconnects.
#[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
fn app_resumed_script(paused_ms: Option<u128>) -> String {
    let paused = paused_ms.map_or_else(|| "null".to_string(), |ms| ms.to_string());
    format!(
        "window.dispatchEvent(new CustomEvent('rein-app-resumed', {{ detail: {{ pausedMs: {paused} }} }}));"
    )
}

/// When the app last left the foreground, in [`boot_time_ms`], for the next
/// resume's `pausedMs`.
#[cfg(any(target_os = "android", target_os = "ios"))]
static PAUSED_AT: std::sync::Mutex<Option<u128>> = std::sync::Mutex::new(None);

/// Milliseconds since boot, deep sleep included.
///
/// `std::time::Instant` is CLOCK_MONOTONIC on Android and CLOCK_UPTIME_RAW on
/// iOS, both of which stop while the phone sleeps, so minutes in a pocket
/// would read as a few seconds and get only the cheap liveness check.
/// Android's CLOCK_BOOTTIME and Apple's CLOCK_MONOTONIC keep counting, and
/// unlike wall time they never jump when the clock is changed.
#[cfg(any(target_os = "android", target_os = "ios"))]
fn boot_time_ms() -> Option<u128> {
    #[cfg(target_os = "android")]
    const CLOCK: libc::clockid_t = libc::CLOCK_BOOTTIME;
    #[cfg(target_os = "ios")]
    const CLOCK: libc::clockid_t = libc::CLOCK_MONOTONIC;
    let mut now = libc::timespec {
        tv_sec: 0,
        tv_nsec: 0,
    };
    // SAFETY: `now` is a valid, writable timespec for the whole call.
    if unsafe { libc::clock_gettime(CLOCK, &mut now) } != 0 {
        return None;
    }
    let secs = u128::try_from(now.tv_sec).ok()?;
    let nanos = u128::try_from(now.tv_nsec).ok()?;
    Some(secs * 1_000 + nanos / 1_000_000)
}

/// How long the app was away, or None (a full resume) when either reading is
/// missing or they run backwards.
#[cfg_attr(not(any(target_os = "android", target_os = "ios")), allow(dead_code))]
fn paused_ms_between(paused_at: Option<u128>, now: Option<u128>) -> Option<u128> {
    now?.checked_sub(paused_at?)
}

/// Upper bound for a logical secret key.
const MAX_SECRET_KEY: usize = 256;
/// Upper bound for one secret, matching the desktop keychain command.
const MAX_SECRET_VALUE: usize = 64 * 1024;

#[cfg(any(target_os = "android", target_os = "ios"))]
struct SecretStore(PluginHandle<tauri::Wry>);

/// The phone's push bridge (ADR-051, ADR-052): FCM on Android, APNs on iOS.
#[cfg(any(target_os = "android", target_os = "ios"))]
struct PushBridge(PluginHandle<tauri::Wry>);

/// The system share sheet (ADR-118): an `ACTION_SEND` chooser on Android and
/// `UIActivityViewController` on iOS.
#[cfg(any(target_os = "android", target_os = "ios"))]
struct ShareBridge(PluginHandle<tauri::Wry>);

/// Upper bound for shared text: a long reply, not a whole transcript.
const MAX_SHARE_TEXT: usize = 256 * 1024;
/// Upper bound for the share sheet's title (Android shows it above the targets).
const MAX_SHARE_TITLE: usize = 512;

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(serde::Serialize)]
struct ShareTextArgs<'a> {
    text: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    title: Option<&'a str>,
}

/// Checks a share request; a blank title is dropped.
fn validate_share(text: &str, title: Option<&str>) -> Result<Option<String>, String> {
    if text.trim().is_empty() {
        return Err("there is nothing to share".into());
    }
    if text.len() > MAX_SHARE_TEXT {
        return Err(format!("the text is larger than {MAX_SHARE_TEXT} bytes"));
    }
    let title = title.map(str::trim).filter(|title| !title.is_empty());
    if let Some(title) = title
        && title.len() > MAX_SHARE_TITLE
    {
        return Err(format!("the title is longer than {MAX_SHARE_TITLE} bytes"));
    }
    Ok(title.map(str::to_string))
}

/// The widgets agents keep (ADR-276) on both phones, and the iPhone's widget
/// and Live Activity (ADR-118).
#[cfg(any(target_os = "android", target_os = "ios"))]
struct GlanceBridge(PluginHandle<tauri::Wry>);

/// Upper bound for a glance snapshot: four rows and their words.
const MAX_GLANCE_SNAPSHOT: usize = 16 * 1024;
/// Upper bound for the agents' widgets: a dozen from each of many computers.
const MAX_HOME_WIDGETS: usize = 256 * 1024;

/// What the iOS build can show; every field is false on other targets.
#[derive(serde::Serialize, serde::Deserialize, Default, Debug, PartialEq)]
#[serde(rename_all = "camelCase")]
struct GlanceStatusValue {
    #[serde(default)]
    widgets: bool,
    #[serde(default)]
    live_activities: bool,
    #[serde(default)]
    live_activities_allowed: bool,
}

#[cfg(target_os = "ios")]
#[derive(serde::Serialize)]
#[serde(rename_all = "camelCase")]
struct GlanceSyncArgs<'a> {
    /// The snapshot as JSON text; the Swift side decodes it itself.
    snapshot: &'a str,
    live_activity: bool,
}

/// Whether this phone can show the widgets agents keep (ADR-276).
#[derive(serde::Serialize, serde::Deserialize, Default, Debug, PartialEq)]
struct HomeWidgetsStatusValue {
    #[serde(default)]
    available: bool,
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(serde::Serialize)]
struct HomeWidgetsSyncArgs<'a> {
    /// The widgets as JSON text; the native side decodes it itself.
    snapshot: &'a str,
}

/// Checks the UI's snapshot and returns it as JSON text for the extension.
///
/// Only the shape is checked here (an object of the version the extension
/// reads, within the size bound); the extension decodes the fields itself and
/// treats a snapshot it cannot read as no snapshot.
fn encode_glance(snapshot: &serde_json::Value) -> Result<String, String> {
    encode_snapshot(snapshot, "the glance snapshot", MAX_GLANCE_SNAPSHOT)
}

/// Checks one of the UI's snapshots, called `what` in an error.
fn encode_snapshot(
    snapshot: &serde_json::Value,
    what: &str,
    most: usize,
) -> Result<String, String> {
    let object = snapshot
        .as_object()
        .ok_or_else(|| format!("{what} is not an object"))?;
    if object.get("v").and_then(serde_json::Value::as_u64) != Some(1) {
        return Err(format!("{what} is not version 1"));
    }
    let text = serde_json::to_string(snapshot).map_err(|error| error.to_string())?;
    if text.len() > most {
        return Err(format!("{what} is larger than {most} bytes"));
    }
    Ok(text)
}

/// The command's answer on every target; the host build reports unavailable.
#[derive(serde::Serialize, serde::Deserialize)]
struct PushStatusValue {
    available: bool,
    permission: String,
    token: Option<String>,
    #[allow(dead_code)]
    channel: bool,
    /// Whether this build handles the frame that removes one thread's
    /// notification (ADR-269); iOS does not say, which means no.
    #[serde(default)]
    clears: bool,
    /// Filled by the shell from its own crate version.
    #[serde(default, rename = "appVersion")]
    app_version: String,
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(serde::Serialize)]
struct PushForegroundArgs<'a> {
    #[serde(rename = "threadId")]
    thread_id: Option<&'a str>,
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(serde::Serialize)]
struct PushEnabledArgs {
    enabled: bool,
}

#[cfg(target_os = "android")]
#[derive(serde::Serialize)]
struct PushReconcileLiveArgs<'a> {
    #[serde(rename = "stoppedThreadIds")]
    stopped_thread_ids: &'a [String],
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(serde::Deserialize)]
struct PushTokenValue {
    token: String,
}

/// The one-shot answer for a notification tap that cold-started the app.
#[derive(serde::Serialize, serde::Deserialize, Default)]
struct PendingPushLink {
    #[serde(default)]
    url: Option<String>,
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(serde::Serialize)]
struct SecretArgs<'a> {
    key: &'a str,
    #[serde(skip_serializing_if = "Option::is_none")]
    value: Option<&'a str>,
}

#[cfg(any(target_os = "android", target_os = "ios"))]
#[derive(serde::Deserialize)]
struct SecretValue {
    value: Option<String>,
}

fn validate_secret_key(key: &str) -> Result<(), String> {
    if key.is_empty() {
        return Err("the secret key must not be empty".into());
    }
    if key.len() > MAX_SECRET_KEY {
        return Err(format!(
            "the secret key is longer than {MAX_SECRET_KEY} bytes"
        ));
    }
    Ok(())
}

/// Reads a secret from the platform keystore.
#[tauri::command]
fn secret_get(app: tauri::AppHandle, key: String) -> Result<Option<String>, String> {
    validate_secret_key(&key)?;

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let store = app.state::<SecretStore>();
        store
            .0
            .run_mobile_plugin::<SecretValue>(
                "secretGet",
                SecretArgs {
                    key: &key,
                    value: None,
                },
            )
            .map(|secret| secret.value)
            .map_err(|error| error.to_string())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        Err("secret storage is only implemented on the mobile shells".into())
    }
}

/// Writes or replaces a secret in the platform keystore.
#[tauri::command]
fn secret_set(app: tauri::AppHandle, key: String, value: String) -> Result<(), String> {
    validate_secret_key(&key)?;
    if value.len() > MAX_SECRET_VALUE {
        return Err(format!(
            "the secret is larger than {MAX_SECRET_VALUE} bytes"
        ));
    }

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let store = app.state::<SecretStore>();
        store
            .0
            .run_mobile_plugin::<()>(
                "secretSet",
                SecretArgs {
                    key: &key,
                    value: Some(&value),
                },
            )
            .map_err(|error| error.to_string())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (app, value);
        Err("secret storage is only implemented on the mobile shells".into())
    }
}

/// Deletes a secret; missing keys are not an error.
#[tauri::command]
fn secret_delete(app: tauri::AppHandle, key: String) -> Result<(), String> {
    validate_secret_key(&key)?;

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let store = app.state::<SecretStore>();
        store
            .0
            .run_mobile_plugin::<()>(
                "secretDelete",
                SecretArgs {
                    key: &key,
                    value: None,
                },
            )
            .map_err(|error| error.to_string())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        Err("secret storage is only implemented on the mobile shells".into())
    }
}

/// This phone's model and platform, which the app registers its rein-connect
/// device with (ADR-100) instead of its WebView's engine.
#[tauri::command]
fn device_info() -> device_info::DeviceInfo {
    device_info::current()
}

/// The page has painted a screen. Independent of OTA probation, which
/// requires several more seconds without a render error.
#[tauri::command]
async fn ui_drawn(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        app.state::<PushBridge>()
            .0
            .run_mobile_plugin_async::<()>("uiDrawn", ())
            .await
            .map_err(|error| error.to_string())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        Ok(())
    }
}

#[derive(serde::Deserialize, serde::Serialize)]
#[serde(rename_all = "lowercase")]
enum HapticKind {
    Selection,
    Impact,
    Success,
    Error,
}

/// Optional feedback for a gesture or completed pairing. The native view
/// chooses the system effect and respects the person's haptic settings.
#[tauri::command]
async fn haptic(app: tauri::AppHandle, kind: HapticKind) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        app.state::<PushBridge>()
            .0
            .run_mobile_plugin_async::<()>("haptic", serde_json::json!({ "kind": kind }))
            .await
            .map_err(|error| error.to_string())
    }
    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (app, kind);
        Ok(())
    }
}

/// Reports whether this build can push, the OS permission, and a cached token.
#[tauri::command]
fn push_status(app: tauri::AppHandle) -> Result<PushStatusValue, String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let bridge = app.state::<PushBridge>();
        let mut status = bridge
            .0
            .run_mobile_plugin::<PushStatusValue>("pushStatus", ())
            .map_err(|error| error.to_string())?;
        status.app_version = env!("CARGO_PKG_VERSION").to_string();
        Ok(status)
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        Ok(PushStatusValue {
            available: false,
            permission: "default".into(),
            token: None,
            channel: false,
            clears: false,
            app_version: env!("CARGO_PKG_VERSION").to_string(),
        })
    }
}

/// Asks for the phone's notification permission (Android 13+, or iOS).
#[tauri::command]
fn push_request_permission(app: tauri::AppHandle) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let bridge = app.state::<PushBridge>();
        bridge
            .0
            .run_mobile_plugin::<()>("pushRequestPermission", ())
            .map_err(|error| error.to_string())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        Err("device alerts are only implemented on the mobile shells".into())
    }
}

/// Returns the current push token: FCM on Android, APNs on iOS.
#[tauri::command]
fn push_token(app: tauri::AppHandle) -> Result<String, String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let bridge = app.state::<PushBridge>();
        bridge
            .0
            .run_mobile_plugin::<PushTokenValue>("pushToken", ())
            .map(|value| value.token)
            .map_err(|error| error.to_string())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        Err("device alerts are only implemented on the mobile shells".into())
    }
}

/// Tells the notification service which thread is on screen, so only that
/// exact thread stays quiet in the foreground.
#[tauri::command]
fn push_set_foreground_thread(
    app: tauri::AppHandle,
    thread_id: Option<String>,
) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let bridge = app.state::<PushBridge>();
        bridge
            .0
            .run_mobile_plugin::<()>(
                "pushSetForegroundThread",
                PushForegroundArgs {
                    thread_id: thread_id.as_deref(),
                },
            )
            .map_err(|error| error.to_string())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (app, thread_id);
        Ok(())
    }
}

/// Mirrors the phone's own switch into the notification service, so a data
/// message that still arrives while Off never reaches the tray.
#[tauri::command]
fn push_set_enabled(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let bridge = app.state::<PushBridge>();
        bridge
            .0
            .run_mobile_plugin::<()>("pushSetEnabled", PushEnabledArgs { enabled })
            .map_err(|error| error.to_string())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (app, enabled);
        Ok(())
    }
}

/// Mirrors the Android Live Updates switch into the notification service
/// (ADR-053). Off also cancels every ongoing entry already showing. iOS has no
/// Live Updates, so the command is a no-op there.
#[tauri::command]
fn push_set_live_updates(app: tauri::AppHandle, enabled: bool) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let bridge = app.state::<PushBridge>();
        bridge
            .0
            .run_mobile_plugin::<()>("pushSetLiveUpdates", PushEnabledArgs { enabled })
            .map_err(|error| error.to_string())
    }

    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, enabled);
        Ok(())
    }
}

/// Cancels the Android Live Updates of `stopped_thread_ids`, the threads the
/// connected machine lists with no turn running. Threads it does not list are
/// left alone: another machine may be running them (ADR-053).
#[tauri::command]
fn push_reconcile_live(
    app: tauri::AppHandle,
    stopped_thread_ids: Vec<String>,
) -> Result<(), String> {
    #[cfg(target_os = "android")]
    {
        let bridge = app.state::<PushBridge>();
        bridge
            .0
            .run_mobile_plugin::<()>(
                "pushReconcileLive",
                PushReconcileLiveArgs {
                    stopped_thread_ids: &stopped_thread_ids,
                },
            )
            .map_err(|error| error.to_string())
    }

    #[cfg(not(target_os = "android"))]
    {
        let _ = (app, stopped_thread_ids);
        Ok(())
    }
}

/// Returns the thread link from a notification tap that cold-started the app.
///
/// iOS buffers the tap natively because the page did not exist when it arrived;
/// the UI reads it once during boot. Android has no such buffer: its intents
/// arrive through `deep_link_current`.
#[tauri::command]
fn push_take_pending_link(app: tauri::AppHandle) -> Result<PendingPushLink, String> {
    #[cfg(target_os = "ios")]
    {
        let bridge = app.state::<PushBridge>();
        bridge
            .0
            .run_mobile_plugin::<PendingPushLink>("pushTakePendingLink", ())
            .map_err(|error| error.to_string())
    }

    #[cfg(not(target_os = "ios"))]
    {
        let _ = app;
        Ok(PendingPushLink::default())
    }
}

/// Opens the system share sheet with `text` (a reply's Markdown source).
#[tauri::command]
fn share_text(app: tauri::AppHandle, text: String, title: Option<String>) -> Result<(), String> {
    let title = validate_share(&text, title.as_deref())?;

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let bridge = app.state::<ShareBridge>();
        bridge
            .0
            .run_mobile_plugin::<()>(
                "shareText",
                ShareTextArgs {
                    text: &text,
                    title: title.as_deref(),
                },
            )
            .map_err(|error| error.to_string())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (app, title);
        Err("the share sheet is only implemented on the mobile shells".into())
    }
}

/// Reports whether this build has the widget extension and can start a Live
/// Activity. Only an iOS build with the extension says yes (ADR-118).
#[tauri::command]
fn glance_status(app: tauri::AppHandle) -> Result<GlanceStatusValue, String> {
    #[cfg(target_os = "ios")]
    {
        let bridge = app.state::<GlanceBridge>();
        bridge
            .0
            .run_mobile_plugin::<GlanceStatusValue>("glanceStatus", ())
            .map_err(|error| error.to_string())
    }

    #[cfg(not(target_os = "ios"))]
    {
        let _ = app;
        Ok(GlanceStatusValue::default())
    }
}

/// Hands the widget and the Live Activity a new snapshot of the agents that
/// need the person and those working. A no-op off iOS.
#[tauri::command]
fn glance_sync(
    app: tauri::AppHandle,
    snapshot: serde_json::Value,
    live_activity: bool,
) -> Result<(), String> {
    let text = encode_glance(&snapshot)?;

    #[cfg(target_os = "ios")]
    {
        let bridge = app.state::<GlanceBridge>();
        bridge
            .0
            .run_mobile_plugin::<()>(
                "glanceSync",
                GlanceSyncArgs {
                    snapshot: &text,
                    live_activity,
                },
            )
            .map_err(|error| error.to_string())
    }

    #[cfg(not(target_os = "ios"))]
    {
        let _ = (app, text, live_activity);
        Ok(())
    }
}

/// Reports whether this phone can show the widgets agents keep: any Android
/// with home-screen widgets, and an iPhone build with the extension on iOS 17
/// or later (ADR-276).
#[tauri::command]
fn home_widgets_status(app: tauri::AppHandle) -> Result<HomeWidgetsStatusValue, String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let bridge = app.state::<GlanceBridge>();
        bridge
            .0
            .run_mobile_plugin::<HomeWidgetsStatusValue>("homeWidgetsStatus", ())
            .map_err(|error| error.to_string())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        Ok(HomeWidgetsStatusValue::default())
    }
}

/// Hands the phone the widgets agents keep and redraws the placed ones. A
/// no-op off the phone.
#[tauri::command]
fn home_widgets_sync(app: tauri::AppHandle, snapshot: serde_json::Value) -> Result<(), String> {
    let text = encode_snapshot(&snapshot, "the widget list", MAX_HOME_WIDGETS)?;

    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        let bridge = app.state::<GlanceBridge>();
        bridge
            .0
            .run_mobile_plugin::<()>("homeWidgetsSync", HomeWidgetsSyncArgs { snapshot: &text })
            .map_err(|error| error.to_string())
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = (app, text);
        Ok(())
    }
}

/// Returns the `rein://` URLs that launched this process, if any.
///
/// Android delivers a cold-start deep link through the launching intent rather
/// than the plugin's new-URL event, so the UI's mobile boot adapter asks for it
/// once per page load, before React mounts.
#[tauri::command]
fn deep_link_current(app: tauri::AppHandle) -> Vec<String> {
    #[cfg(any(target_os = "android", target_os = "ios"))]
    {
        use tauri_plugin_deep_link::DeepLinkExt;
        app.deep_link()
            .get_current()
            .ok()
            .flatten()
            .map(|urls| urls.into_iter().map(|url| url.to_string()).collect())
            .unwrap_or_default()
    }

    #[cfg(not(any(target_os = "android", target_os = "ios")))]
    {
        let _ = app;
        Vec::new()
    }
}

/// The interface update state: which bundle is running, what is staged and
/// how the last check went (ADR-120).
#[tauri::command]
fn ota_status(ota: tauri::State<'_, Arc<ota::Ota>>) -> ota::OtaStatus {
    ota.status()
}

/// What `ota_check` answers.
#[derive(serde::Serialize)]
struct OtaCheckResult {
    outcome: ota::Outcome,
    status: ota::OtaStatus,
}

/// Checks for a newer interface now and downloads it; it runs from the next
/// start (or `ota_apply_now`). Runs off the main thread.
#[tauri::command]
async fn ota_check(ota: tauri::State<'_, Arc<ota::Ota>>) -> Result<OtaCheckResult, String> {
    let ota = Arc::clone(&ota);
    tauri::async_runtime::spawn_blocking(move || {
        let outcome = ota.check(&ota.http(), false);
        OtaCheckResult {
            outcome,
            status: ota.status(),
        }
    })
    .await
    .map_err(|error| error.to_string())
}

/// "Restart to update": serves the staged interface now and reloads the page.
///
/// `automatic` is the interface applying an update on its own at a safe
/// return to the app; it leaves an update that once failed to start staged
/// until its cooldown is over. An interface without the argument is a tap.
#[tauri::command]
fn ota_apply_now(
    app: tauri::AppHandle,
    ota: tauri::State<'_, Arc<ota::Ota>>,
    automatic: Option<bool>,
) -> Result<(), String> {
    use tauri::Manager as _;
    ota.apply_now(automatic.unwrap_or(false))?;
    let window = app
        .get_webview_window("main")
        .ok_or_else(|| "the main window is gone".to_string())?;
    window.reload().map_err(|error| error.to_string())
}

/// The interface drew its first screen; a new bundle is kept from now on.
#[tauri::command]
fn ota_mark_healthy(ota: tauri::State<'_, Arc<ota::Ota>>) {
    ota.mark_healthy();
}

/// An automatic check (launch, resume) on its own thread; a staged bundle is
/// announced to the page with a DOM event. The event is only a nudge: a page
/// that was not listening yet reads the same staging from `ota_status`, which
/// it calls after it starts listening (`phoneOtaStore.ts`).
fn spawn_automatic_ota_check<R: tauri::Runtime>(app: &tauri::AppHandle<R>) {
    use tauri::Manager as _;
    let Some(ota) = app.try_state::<Arc<ota::Ota>>().map(|ota| Arc::clone(&ota)) else {
        return;
    };
    if !ota.enabled() {
        return;
    }
    let app = app.clone();
    std::thread::spawn(move || {
        if ota.check(&ota.http(), true) == ota::Outcome::Staged
            && let Some(window) = app.get_webview_window("main")
            && let Some(pending) = ota.status().pending
            && let Ok(detail) = serde_json::to_string(&pending.id)
        {
            let _ = window.eval(format!(
                "window.dispatchEvent(new CustomEvent('{}', {{ detail: {detail} }}));",
                ota::STAGED_EVENT
            ));
        }
    });
}

/// Build and run the mobile shell.
#[cfg_attr(mobile, tauri::mobile_entry_point)]
pub fn run() {
    // The interface comes from the active downloaded bundle, or the one built
    // into the app (ADR-120). The provider wraps the embedded assets.
    let ota = Arc::new(ota::Ota::new(ota::BuildConfig::from_build()));
    let mut context = tauri::generate_context!();
    let embedded = context.set_assets(Box::new(ota::assets::Unset));
    context.set_assets(Box::new(ota::assets::OtaAssets::new(embedded, ota)));

    let builder = tauri::Builder::default()
        // A prepared preview gets its own origin, because a `srcdoc` frame
        // would inherit this window's `script-src 'self'` policy.
        .manage(preview::PreviewStore::default())
        .manage(port_forward::Forwards::default())
        .register_uri_scheme_protocol(preview::PREVIEW_SCHEME, |context, request| {
            use tauri::Manager as _;
            let store = context.app_handle().state::<preview::PreviewStore>();
            preview::respond(&store, &request)
        })
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_deep_link::init())
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("rein-secret-store")
                .setup(|app, api| {
                    #[cfg(target_os = "android")]
                    {
                        let handle =
                            api.register_android_plugin("dev.spwnd.rein", "SecretStorePlugin")?;
                        app.manage(SecretStore(handle));
                    }
                    #[cfg(target_os = "ios")]
                    {
                        let handle = api.register_ios_plugin(init_plugin_rein_secret_store)?;
                        app.manage(SecretStore(handle));
                    }
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    {
                        let _ = (app, api);
                    }
                    Ok(())
                })
                .build(),
        )
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("rein-push")
                .setup(|app, api| {
                    #[cfg(target_os = "android")]
                    {
                        let handle = api.register_android_plugin("dev.spwnd.rein", "PushPlugin")?;
                        app.manage(PushBridge(handle));
                    }
                    #[cfg(target_os = "ios")]
                    {
                        let handle = api.register_ios_plugin(init_plugin_rein_push)?;
                        app.manage(PushBridge(handle));
                    }
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    {
                        let _ = (app, api);
                    }
                    Ok(())
                })
                .build(),
        )
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("rein-share")
                .setup(|app, api| {
                    #[cfg(target_os = "android")]
                    {
                        let handle = api.register_android_plugin("dev.spwnd.rein", "SharePlugin")?;
                        app.manage(ShareBridge(handle));
                    }
                    #[cfg(target_os = "ios")]
                    {
                        let handle = api.register_ios_plugin(init_plugin_rein_share)?;
                        app.manage(ShareBridge(handle));
                    }
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    {
                        let _ = (app, api);
                    }
                    Ok(())
                })
                .build(),
        )
        .plugin(
            tauri::plugin::Builder::<tauri::Wry>::new("rein-glance")
                .setup(|app, api| {
                    #[cfg(target_os = "android")]
                    {
                        let handle =
                            api.register_android_plugin("dev.spwnd.rein", "HomeWidgetPlugin")?;
                        app.manage(GlanceBridge(handle));
                    }
                    #[cfg(target_os = "ios")]
                    {
                        let handle = api.register_ios_plugin(init_plugin_rein_glance)?;
                        app.manage(GlanceBridge(handle));
                    }
                    #[cfg(not(any(target_os = "android", target_os = "ios")))]
                    {
                        let _ = (app, api);
                    }
                    Ok(())
                })
                .build(),
        )
        .invoke_handler(tauri::generate_handler![
            port_forward::forward_listen,
            port_forward::forward_next,
            port_forward::forward_write,
            port_forward::forward_credit,
            port_forward::forward_eof,
            port_forward::forward_close,
            port_forward::forward_stop,
            port_forward::forward_stop_all,
            secret_get,
            secret_set,
            secret_delete,
            device_info,
            ui_drawn,
            haptic,
            push_status,
            push_request_permission,
            push_token,
            push_set_foreground_thread,
            push_set_enabled,
            push_set_live_updates,
            push_reconcile_live,
            push_take_pending_link,
            share_text,
            share_file::share_file,
            share_inbox::shared_pending,
            share_inbox::shared_read,
            share_inbox::shared_done,
            share_inbox::shared_discard,
            glance_status,
            glance_sync,
            home_widgets_status,
            home_widgets_sync,
            deep_link_current,
            preview::preview_capabilities,
            preview::preview_prepare,
            preview::preview_release,
            ota_status,
            ota_check,
            ota_apply_now,
            ota_mark_healthy
        ])
        .setup(|_app| {
            // The window is created here rather than from the config
            // (`"create": false`): the asset provider picks this launch's
            // interface bundle in its own setup, which Tauri runs after the
            // config's windows exist, and the first page must not be served
            // before that choice.
            {
                let config = _app
                    .config()
                    .app
                    .windows
                    .iter()
                    .find(|window| window.label == "main")
                    .cloned()
                    .ok_or("tauri.conf.json has no main window")?;
                tauri::WebviewWindowBuilder::from_config(_app.handle(), &config)?.build()?;
            }
            spawn_automatic_ota_check(_app.handle());
            share_file::clear_old_copies(_app.handle());

            // Warm-start deep links are pushed into the WebView as a DOM event
            // (and a Tauri event for future listeners) instead of relying on
            // the UI importing the deep-link JS package.
            #[cfg(any(target_os = "android", target_os = "ios"))]
            {
                use tauri::Emitter;
                use tauri_plugin_deep_link::DeepLinkExt;

                let handle = _app.handle().clone();
                _app.deep_link().on_open_url(move |event| {
                    let urls: Vec<String> =
                        event.urls().into_iter().map(|url| url.to_string()).collect();
                    if let Some(window) = handle.get_webview_window("main") {
                        let _ = window.emit("rein://deep-link", urls.clone());
                        if let Ok(detail) = serde_json::to_string(&urls) {
                            let _ = window.eval(format!(
                                "window.dispatchEvent(new CustomEvent('rein-deep-link', {{ detail: {detail} }}));"
                            ));
                        }
                    }
                });
            }
            Ok(())
        });

    #[cfg(any(target_os = "android", target_os = "ios"))]
    let builder = builder.plugin(tauri_plugin_barcode_scanner::init());

    // The app came back to the foreground: tell the UI, whose client checks
    // its connection at once (a cheap request with a 3 s deadline, then a
    // reconnect) instead of trusting a socket that died while the phone
    // slept (ADR-092). A DOM event needs no Tauri JS package in the UI.
    #[cfg(any(target_os = "android", target_os = "ios"))]
    let builder = builder.on_window_event(|window, event| {
        if matches!(event, tauri::WindowEvent::Suspended) {
            *PAUSED_AT
                .lock()
                .unwrap_or_else(|poison| poison.into_inner()) = boot_time_ms();
            // An unconfirmed interface update counts its time in front, so a
            // glance ended later in the background is no strike (ADR-120).
            if let Some(ota) = window.app_handle().try_state::<Arc<ota::Ota>>() {
                ota.note_suspended();
            }
        }
        if matches!(event, tauri::WindowEvent::Resumed) {
            if let Some(ota) = window.app_handle().try_state::<Arc<ota::Ota>>() {
                ota.note_resumed();
            }
            // How long the app was away; see `app_resumed_script`.
            let paused = paused_ms_between(
                PAUSED_AT
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner())
                    .take(),
                boot_time_ms(),
            );
            if let Some(webview) = window.app_handle().get_webview_window(window.label()) {
                let _ = webview.eval(app_resumed_script(paused));
            }
            // At most once an hour (ADR-120).
            spawn_automatic_ota_check(window.app_handle());
        }
        // On iOS, tao sends `Suspended` on willResignActive but `Resumed`
        // only on willEnterForeground, so pulling down Control Center or
        // Notification Center, peeking at the app switcher or answering a
        // system prompt ends with only `Focused(true)` (didBecomeActive).
        // Count the app as back in front then too; on a real return both
        // arrive and `note_resumed` is idempotent.
        if matches!(event, tauri::WindowEvent::Focused(true)) {
            if let Some(ota) = window.app_handle().try_state::<Arc<ota::Ota>>() {
                ota.note_resumed();
            }
            // The app never left the foreground, so the next real return
            // must not measure its time away from that earlier `Suspended`.
            // A real return sends `Resumed` before `Focused(true)` and has
            // already taken the mark. Android always pairs onPause with
            // onResume, and its focus can come first, so it keeps the mark.
            #[cfg(target_os = "ios")]
            {
                *PAUSED_AT
                    .lock()
                    .unwrap_or_else(|poison| poison.into_inner()) = None;
            }
        }
    });

    builder
        .run(context)
        .expect("error while running the rein mobile shell");
}

#[cfg(test)]
mod tests {
    use super::{
        MAX_GLANCE_SNAPSHOT, MAX_SHARE_TEXT, MAX_SHARE_TITLE, PendingPushLink, PushStatusValue,
        app_resumed_script, encode_glance, encode_snapshot, paused_ms_between, validate_share,
    };

    /// What `buildGlance` (apps/ui/src/features/notifications/glance.ts) sends.
    fn glance(rows: usize) -> serde_json::Value {
        let row = serde_json::json!({
            "id": "th_1",
            "title": "Fix the login test",
            "detail": "api · Needs approval",
            "state": "approval",
            "url": "rein://thread/th_1",
        });
        serde_json::json!({
            "v": 1,
            "at": 1_765_195_200_000_u64,
            "needsYou": 1,
            "working": 0,
            "headline": "1 needs you",
            "rows": vec![row; rows],
            "words": { "empty": "Nothing running", "stale": "Not updated lately", "title": "rein" },
        })
    }

    #[test]
    fn the_resume_event_says_how_long_the_app_was_away() {
        assert_eq!(
            app_resumed_script(Some(2_000)),
            "window.dispatchEvent(new CustomEvent('rein-app-resumed', { detail: { pausedMs: 2000 } }));"
        );
        assert_eq!(
            app_resumed_script(None),
            "window.dispatchEvent(new CustomEvent('rein-app-resumed', { detail: { pausedMs: null } }));"
        );
    }

    #[test]
    fn the_time_away_needs_both_readings_in_order() {
        // Boot time keeps counting through deep sleep, so ten minutes in a
        // pocket read as ten minutes.
        assert_eq!(paused_ms_between(Some(5_000), Some(605_000)), Some(600_000));
        assert_eq!(paused_ms_between(None, Some(605_000)), None);
        assert_eq!(paused_ms_between(Some(5_000), None), None);
        assert_eq!(paused_ms_between(Some(9_000), Some(5_000)), None);
    }

    #[test]
    fn a_glance_snapshot_from_the_ui_is_passed_on_as_json_text() {
        let snapshot = glance(4);
        let text = encode_glance(&snapshot).expect("a UI snapshot is accepted");
        let back: serde_json::Value = serde_json::from_str(&text).expect("valid JSON");
        assert_eq!(back, snapshot);
    }

    #[test]
    fn a_glance_snapshot_must_be_a_version_1_object() {
        assert!(encode_glance(&serde_json::json!([1])).is_err());
        assert!(encode_glance(&serde_json::json!("v1")).is_err());
        let mut snapshot = glance(1);
        snapshot["v"] = serde_json::json!(2);
        assert!(encode_glance(&snapshot).is_err());
        // 1.0 is not the integer the extension decodes.
        snapshot["v"] = serde_json::json!(1.0);
        assert!(encode_glance(&snapshot).is_err());
        snapshot["v"] = serde_json::json!("1");
        assert!(encode_glance(&snapshot).is_err());
        snapshot.as_object_mut().expect("object").remove("v");
        assert!(encode_glance(&snapshot).is_err());
    }

    #[test]
    fn a_glance_snapshot_is_bounded() {
        let mut snapshot = glance(1);
        let room = MAX_GLANCE_SNAPSHOT - encode_glance(&snapshot).expect("small").len();
        snapshot["headline"] = serde_json::json!(format!("1 needs you{}", "x".repeat(room)));
        assert_eq!(
            encode_glance(&snapshot)
                .expect("exactly at the bound")
                .len(),
            MAX_GLANCE_SNAPSHOT
        );
        snapshot["headline"] = serde_json::json!(format!("1 needs you{}", "x".repeat(room + 1)));
        assert!(encode_glance(&snapshot).is_err());
    }

    #[test]
    fn a_widget_list_is_checked_like_a_glance_snapshot() {
        let list = serde_json::json!({
            "v": 1,
            "widgets": [],
            "words": { "choose": "Choose a widget", "gone": "Removed" },
        });
        let encode = |value, most| encode_snapshot(value, "the widget list", most);
        let text = encode(&list, 1024).expect("a UI list is accepted");
        assert!(encode(&list, text.len()).is_ok());
        assert_eq!(
            encode(&list, text.len() - 1),
            Err(format!(
                "the widget list is larger than {} bytes",
                text.len() - 1
            ))
        );
        assert_eq!(
            encode(&serde_json::json!({ "v": 2 }), 1024),
            Err("the widget list is not version 1".to_string())
        );
    }

    #[test]
    fn a_share_needs_words_and_drops_a_blank_title() {
        assert!(validate_share("  \n ", None).is_err());
        assert_eq!(validate_share("done", Some("  ")), Ok(None));
        assert_eq!(
            validate_share("done", Some(" Fix the login test ")),
            Ok(Some("Fix the login test".to_string()))
        );
    }

    #[test]
    fn a_share_is_bounded() {
        assert!(validate_share(&"a".repeat(MAX_SHARE_TEXT + 1), None).is_err());
        assert!(validate_share("done", Some(&"t".repeat(MAX_SHARE_TITLE + 1))).is_err());
        assert!(validate_share(&"a".repeat(MAX_SHARE_TEXT), None).is_ok());
    }

    #[test]
    fn a_pending_push_link_serialises_as_url_or_null() {
        let none = serde_json::to_value(PendingPushLink::default()).expect("serialise");
        assert_eq!(none["url"], serde_json::Value::Null);
        let link = serde_json::to_value(PendingPushLink {
            url: Some("rein://thread/th_1".to_string()),
        })
        .expect("serialise");
        assert_eq!(link["url"], "rein://thread/th_1");
    }

    #[test]
    fn the_push_status_uses_the_key_the_ui_reads() {
        let value = PushStatusValue {
            available: true,
            permission: "granted".to_string(),
            token: None,
            channel: true,
            clears: true,
            app_version: "1.2.3".to_string(),
        };
        let json = serde_json::to_value(&value).expect("serialise push status");
        assert_eq!(json["clears"], true);
        assert_eq!(json["appVersion"], "1.2.3");
        assert!(
            json.get("app_version").is_none(),
            "the UI reads appVersion, not the Rust field name"
        );
    }
}
