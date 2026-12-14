//! The device hub: simulators, emulators and Android phones beside a thread
//! (ADR-153).
//!
//! The daemon finds `adb`, the Android Emulator and `xcrun simctl`, lists the
//! devices they reach, starts and stops emulators and Simulators, sends input
//! to Android devices and streams any running device's screen as JPEG stills.
//!
//! One capture loop runs per watched device, shared by every connection that
//! watches it, and stops as soon as the last watcher leaves: a stream only
//! costs anything while someone looks at it. Each connection gets the newest
//! still only when it has drawn the one before (see [`ConnectionDevices`]),
//! so a slow link drops stills instead of queueing them.
//!
//! It all sits behind Settings → Labs → **Devices**, off by default. While it
//! is off no tool runs, nothing is listed, and turning it off ends every
//! stream.

pub mod command;
pub mod frame;
pub mod parse;
pub mod toolchain;
pub mod tools;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rein_protocol::{
    BinaryFrame, BinaryKind, DEVICE_MAX_FPS, DeviceInput, DeviceKind, DevicePlatform, DeviceState,
    DeviceStreamEnd, DeviceSummary, ProtoError, ProtoErrorCode, ServerFrame,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast, mpsc, watch};
use tokio::task::JoinHandle;

use crate::server::Outbound;
use command::InputError;
use frame::Still;
use toolchain::{ToolEnv, Toolchain};

/// How long a listing tool may take.
const LIST_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one device query (`getprop`, `emu avd name`) may take.
const QUERY_TIMEOUT: Duration = Duration::from_secs(4);
/// How long one screenshot may take.
const CAPTURE_TIMEOUT: Duration = Duration::from_secs(10);
/// How long one input command may take.
const INPUT_TIMEOUT: Duration = Duration::from_secs(10);
/// How long booting a Simulator may take to return.
const BOOT_TIMEOUT: Duration = Duration::from_secs(90);
/// Captures in a row that may fail before a stream ends.
const FAILURES_BEFORE_END: u32 = 3;
/// Stills one connection may have in flight on one stream before it says it
/// drew them.
const STILLS_IN_FLIGHT: u64 = 2;

/// The Labs switches, stored in `devices.json`.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct DeviceSettings {
    /// Settings → Labs → **Devices**.
    #[serde(default)]
    pub enabled: bool,
    /// Settings → Labs → **Agents can use devices**.
    #[serde(default)]
    pub agent_tools: bool,
}

/// What one listing found.
#[derive(Clone, Debug, Default)]
pub struct Listing {
    /// Where each tool is.
    pub tools: Toolchain,
    /// The devices, Android first, running first.
    pub devices: Vec<DeviceSummary>,
    /// What went wrong, in the tools' own words.
    pub problems: Vec<String>,
}

/// A running device, as the commands address it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Android { adb: PathBuf, serial: String },
    Ios { xcrun: PathBuf, udid: String },
}

impl Target {
    fn key(&self) -> &str {
        match self {
            Self::Android { serial, .. } => serial,
            Self::Ios { udid, .. } => udid,
        }
    }
}

/// What a capture loop publishes to its watchers.
#[derive(Clone, Debug)]
pub enum StreamEvent {
    /// No still yet.
    Waiting,
    /// The newest still; `seq` counts the stills of this loop.
    Still {
        /// Counts the stills of this loop.
        seq: u64,
        /// The still.
        still: Arc<Still>,
    },
    /// The stream ended.
    Ended(DeviceStreamEnd),
}

struct Stream {
    events: watch::Sender<StreamEvent>,
    /// Takes the next still now (after an input) instead of at the next tick.
    wake: Notify,
}

/// Timing the tests shorten.
#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// Shortest gap between two captures of one device.
    pub interval: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            interval: Duration::from_millis(1000 / u64::from(DEVICE_MAX_FPS)),
        }
    }
}

/// The daemon-wide device hub.
pub struct DeviceService {
    settings_path: PathBuf,
    env: ToolEnv,
    timing: Timing,
    settings: watch::Sender<DeviceSettings>,
    /// Each change of the switches, for every connection's forwarder.
    changes: broadcast::Sender<DeviceSettings>,
    settings_write: Mutex<()>,
    streams: Mutex<HashMap<String, Arc<Stream>>>,
    /// Each device's screen size in device pixels, from its newest still.
    screens: Mutex<HashMap<String, (u32, u32)>>,
    /// Each device's id and platform from the newest listing; input and
    /// watches only reach a device a listing named.
    known: Mutex<HashMap<String, (DevicePlatform, DeviceState)>>,
}

fn proto(code: ProtoErrorCode, message: impl Into<String>, hint: impl Into<String>) -> ProtoError {
    ProtoError::new(code, message, hint)
}

fn turned_off() -> ProtoError {
    proto(
        ProtoErrorCode::Forbidden,
        "Devices is turned off on this computer",
        "Turn it on in Settings → Labs → Devices",
    )
}

fn tool_failed(error: String) -> ProtoError {
    proto(
        ProtoErrorCode::Internal,
        error,
        "Check that the device is still connected, then try again",
    )
}

impl DeviceService {
    /// Opens the hub with the settings in `data_dir`.
    pub fn new(data_dir: &Path, env: ToolEnv, timing: Timing) -> Arc<Self> {
        let settings_path = data_dir.join("devices.json");
        let settings = std::fs::read(&settings_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        Arc::new(Self {
            settings_path,
            env,
            timing,
            settings: watch::Sender::new(settings),
            changes: broadcast::channel(8).0,
            settings_write: Mutex::new(()),
            streams: Mutex::new(HashMap::new()),
            screens: Mutex::new(HashMap::new()),
            known: Mutex::new(HashMap::new()),
        })
    }

    /// The Labs switches.
    pub fn settings(&self) -> DeviceSettings {
        *self.settings.borrow()
    }

    /// Whether the agents rein runs here see the `device_*` tools.
    pub fn agent_tools_enabled(&self) -> bool {
        let settings = self.settings();
        settings.enabled && settings.agent_tools
    }

    /// Changes the Labs switches. Turning Devices off ends every stream.
    pub fn set_settings(
        &self,
        enabled: Option<bool>,
        agent_tools: Option<bool>,
    ) -> Result<DeviceSettings, String> {
        let _write = self
            .settings_write
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut next = self.settings();
        if let Some(enabled) = enabled {
            next.enabled = enabled;
        }
        if let Some(agent_tools) = agent_tools {
            next.agent_tools = agent_tools;
        }
        let bytes = serde_json::to_vec_pretty(&next)
            .map_err(|error| format!("could not encode the device settings: {error}"))?;
        crate::rewind::write_atomic(&self.settings_path, &bytes)?;
        self.settings.send_replace(next);
        let _ = self.changes.send(next);
        Ok(next)
    }

    /// Each later change of the switches.
    pub fn subscribe(&self) -> broadcast::Receiver<DeviceSettings> {
        self.changes.subscribe()
    }

    fn require_enabled(&self) -> Result<(), ProtoError> {
        if self.settings().enabled {
            Ok(())
        } else {
            Err(turned_off())
        }
    }

    /// Lists the tools and devices. Runs nothing while Devices is off.
    pub async fn list(&self) -> Listing {
        if !self.settings().enabled {
            return Listing::default();
        }
        let tools = Toolchain::detect(&self.env);
        let mut listing = Listing {
            tools: tools.clone(),
            ..Listing::default()
        };
        if let Some(adb) = &tools.adb {
            self.list_android(adb, tools.emulator.as_deref(), &mut listing)
                .await;
        }
        if let Some(xcrun) = &tools.xcrun {
            let args = ["simctl", "list", "-j", "devices"].map(str::to_owned);
            match command::run(xcrun, &args, LIST_TIMEOUT).await {
                Ok(output) => match parse::simctl_devices(&output.text()) {
                    Ok(devices) => listing.devices.extend(devices),
                    Err(error) => listing.problems.push(error),
                },
                Err(error) => listing.problems.push(error),
            }
        }
        listing.devices.sort_by(|a, b| {
            let rank = |d: &DeviceSummary| {
                (
                    d.platform != DevicePlatform::Android,
                    d.state != DeviceState::Running,
                )
            };
            rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name))
        });
        *self.known.lock().unwrap_or_else(|p| p.into_inner()) = listing
            .devices
            .iter()
            .map(|d| (d.id.clone(), (d.platform, d.state)))
            .collect();
        listing
    }

    async fn list_android(&self, adb: &Path, emulator: Option<&Path>, listing: &mut Listing) {
        let args = ["devices", "-l"].map(str::to_owned);
        let mut running_avds = Vec::new();
        match command::run(adb, &args, LIST_TIMEOUT).await {
            Ok(output) => {
                for device in parse::adb_devices(&output.text()) {
                    let kind = if device.is_emulator() {
                        DeviceKind::Emulator
                    } else {
                        DeviceKind::Physical
                    };
                    let mut summary = DeviceSummary {
                        id: device.serial.clone(),
                        name: device
                            .model
                            .clone()
                            .unwrap_or_else(|| device.serial.clone()),
                        platform: DevicePlatform::Android,
                        kind,
                        state: device.state,
                        os_version: None,
                        accepts_input: device.state == DeviceState::Running,
                    };
                    if device.state == DeviceState::Running {
                        let props = command::run(
                            adb,
                            &command::adb_shell(&device.serial, &["getprop"]),
                            QUERY_TIMEOUT,
                        )
                        .await
                        .map(|output| parse::getprop(&output.text()))
                        .unwrap_or_default();
                        summary.os_version = props.get("ro.build.version.release").cloned();
                        if let Some(model) = props.get("ro.product.model") {
                            summary.name = model.clone();
                        }
                        if device.is_emulator() {
                            if props.get("sys.boot_completed").map(String::as_str) != Some("1") {
                                summary.state = DeviceState::Booting;
                                summary.accepts_input = false;
                            }
                            let args =
                                ["-s", &device.serial, "emu", "avd", "name"].map(str::to_owned);
                            if let Some(name) = command::run(adb, &args, QUERY_TIMEOUT)
                                .await
                                .ok()
                                .and_then(|output| parse::emu_avd_name(&output.text()))
                            {
                                summary.name = name.replace('_', " ");
                                running_avds.push(name);
                            }
                        }
                    }
                    listing.devices.push(summary);
                }
            }
            Err(error) => listing.problems.push(error),
        }
        let Some(emulator) = emulator else {
            return;
        };
        match command::run(emulator, &["-list-avds".to_owned()], LIST_TIMEOUT).await {
            Ok(output) => {
                for name in parse::avd_names(&output.text()) {
                    if running_avds.contains(&name) {
                        continue;
                    }
                    listing.devices.push(DeviceSummary {
                        id: format!("avd:{name}"),
                        name: name.replace('_', " "),
                        platform: DevicePlatform::Android,
                        kind: DeviceKind::Emulator,
                        state: DeviceState::Off,
                        os_version: None,
                        accepts_input: false,
                    });
                }
            }
            Err(error) => listing.problems.push(error),
        }
    }

    /// The running device `id` names, from the newest listing or a fresh one.
    async fn target(&self, id: &str) -> Result<Target, ProtoError> {
        self.require_enabled()?;
        let not_found = || {
            proto(
                ProtoErrorCode::NotFound,
                format!("No device \"{id}\" on this computer"),
                "List the devices again",
            )
        };
        if !parse::plausible_id(id) {
            return Err(not_found());
        }
        let cached = self
            .known
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .copied();
        let (platform, state) = match cached {
            Some(entry @ (_, DeviceState::Running)) => entry,
            _ => {
                let listing = self.list().await;
                let device = listing
                    .devices
                    .iter()
                    .find(|d| d.id == id)
                    .ok_or_else(not_found)?;
                (device.platform, device.state)
            }
        };
        if state != DeviceState::Running {
            return Err(proto(
                ProtoErrorCode::Conflict,
                "The device is not running",
                "Start it, then try again",
            ));
        }
        let tools = Toolchain::detect(&self.env);
        match platform {
            DevicePlatform::Android => Ok(Target::Android {
                adb: tools
                    .adb
                    .ok_or_else(|| tool_failed("adb is no longer installed".into()))?,
                serial: id.to_owned(),
            }),
            DevicePlatform::Ios => Ok(Target::Ios {
                xcrun: tools
                    .xcrun
                    .ok_or_else(|| tool_failed("xcrun is no longer installed".into()))?,
                udid: id.to_owned(),
            }),
        }
    }

    /// Starts an AVD (`avd:<name>`) or boots a Simulator.
    pub async fn start(&self, id: &str) -> Result<(), ProtoError> {
        self.require_enabled()?;
        if let Some(name) = id.strip_prefix("avd:") {
            return self.start_avd(name).await;
        }
        let listing = self.list().await;
        let device = listing
            .devices
            .iter()
            .find(|d| d.id == id && d.platform == DevicePlatform::Ios)
            .ok_or_else(|| {
                proto(
                    ProtoErrorCode::NotFound,
                    format!("No device \"{id}\" that rein can start"),
                    "List the devices again",
                )
            })?;
        if device.state != DeviceState::Off {
            return Ok(());
        }
        let xcrun = listing
            .tools
            .xcrun
            .clone()
            .ok_or_else(|| tool_failed("xcrun is no longer installed".into()))?;
        let args = vec!["simctl".into(), "boot".into(), device.id.clone()];
        command::run(&xcrun, &args, BOOT_TIMEOUT)
            .await
            .map(|_| ())
            .map_err(tool_failed)
    }

    async fn start_avd(&self, name: &str) -> Result<(), ProtoError> {
        let tools = Toolchain::detect(&self.env);
        let emulator = tools.emulator.ok_or_else(|| {
            proto(
                ProtoErrorCode::Unsupported,
                "The Android Emulator is not installed on this computer",
                "Install it from Android Studio's SDK Manager",
            )
        })?;
        // Only a name the emulator itself lists, so nothing else reaches
        // its command line.
        let avds = command::run(&emulator, &["-list-avds".to_owned()], LIST_TIMEOUT)
            .await
            .map(|output| parse::avd_names(&output.text()))
            .map_err(tool_failed)?;
        if !parse::plausible_avd(name) || !avds.iter().any(|avd| avd == name) {
            return Err(proto(
                ProtoErrorCode::NotFound,
                format!("No Android Virtual Device named \"{name}\""),
                "Create it in Android Studio's Device Manager",
            ));
        }
        let mut args = vec![
            "-avd".to_owned(),
            name.to_owned(),
            "-no-boot-anim".to_owned(),
        ];
        if !self.env.has_display {
            args.push("-no-window".to_owned());
        }
        spawn_detached(&emulator, &args).map_err(tool_failed)
    }

    /// Stops a running emulator or Simulator.
    pub async fn stop(&self, id: &str) -> Result<(), ProtoError> {
        let target = self.target(id).await?;
        let (program, args) = match &target {
            Target::Android { adb, serial } => {
                if !serial.starts_with("emulator-") {
                    return Err(proto(
                        ProtoErrorCode::Unsupported,
                        "A phone can't be turned off from rein",
                        "Unplug it or turn it off on the phone",
                    ));
                }
                (
                    adb,
                    ["-s", serial, "emu", "kill"].map(str::to_owned).to_vec(),
                )
            }
            Target::Ios { xcrun, udid } => (
                xcrun,
                ["simctl", "shutdown", udid].map(str::to_owned).to_vec(),
            ),
        };
        command::run(program, &args, LIST_TIMEOUT)
            .await
            .map_err(tool_failed)?;
        self.known
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        Ok(())
    }

    /// Sends one input to a running Android device.
    pub async fn input(&self, id: &str, input: &DeviceInput) -> Result<(), ProtoError> {
        let target = self.target(id).await?;
        let Target::Android { adb, serial } = &target else {
            return Err(proto(
                ProtoErrorCode::Unsupported,
                "iOS Simulators are view-only in rein for now",
                "Use the Simulator app on that Mac to tap and type",
            ));
        };
        let calls = if matches!(input, DeviceInput::Rotate) {
            let current = command::run(
                adb,
                &command::adb_shell(serial, &["settings", "get", "system", "user_rotation"]),
                INPUT_TIMEOUT,
            )
            .await
            .map_err(tool_failed)?
            .text();
            let next = if matches!(current.trim(), "1" | "3") {
                "0"
            } else {
                "1"
            };
            vec![
                vec!["settings", "put", "system", "accelerometer_rotation", "0"],
                vec!["settings", "put", "system", "user_rotation", next],
            ]
            .into_iter()
            .map(|words| words.into_iter().map(str::to_owned).collect())
            .collect()
        } else {
            let (width, height) = match self.screen(serial) {
                Some(size) => size,
                None => {
                    let still = capture(&target).await.map_err(tool_failed)?;
                    self.remember_screen(serial, &still);
                    (still.screen_width, still.screen_height)
                }
            };
            command::android_input(input, width, height).map_err(input_error)?
        };
        for words in calls {
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            command::run(adb, &command::adb_shell(serial, &words), INPUT_TIMEOUT)
                .await
                .map_err(tool_failed)?;
        }
        if let Some(stream) = self
            .streams
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(serial)
        {
            stream.wake.notify_one();
        }
        Ok(())
    }

    fn screen(&self, key: &str) -> Option<(u32, u32)> {
        self.screens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .copied()
    }

    fn remember_screen(&self, key: &str, still: &Still) {
        self.screens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(key.to_owned(), (still.screen_width, still.screen_height));
    }

    /// Takes one still now, for an agent's screenshot.
    pub async fn screenshot(&self, id: &str) -> Result<Still, ProtoError> {
        let target = self.target(id).await?;
        let still = capture(&target).await.map_err(tool_failed)?;
        self.remember_screen(target.key(), &still);
        Ok(still)
    }

    /// Follows a running device's screen. The capture loop starts with the
    /// first watcher and ends after the last.
    pub async fn watch(
        self: &Arc<Self>,
        id: &str,
    ) -> Result<watch::Receiver<StreamEvent>, ProtoError> {
        let target = self.target(id).await?;
        let mut streams = self.streams.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(stream) = streams.get(target.key()) {
            return Ok(stream.events.subscribe());
        }
        let stream = Arc::new(Stream {
            events: watch::Sender::new(StreamEvent::Waiting),
            wake: Notify::new(),
        });
        let events = stream.events.subscribe();
        streams.insert(target.key().to_owned(), Arc::clone(&stream));
        drop(streams);
        tokio::spawn(Arc::clone(self).capture_loop(target, stream));
        Ok(events)
    }

    /// How many devices are being captured now.
    pub fn active_streams(&self) -> usize {
        self.streams.lock().unwrap_or_else(|p| p.into_inner()).len()
    }

    /// Ends the loop if nobody watches. Runs under the streams lock, the one
    /// [`Self::watch`] subscribes under, so a new watcher either joins this
    /// loop before the check or starts a new one after it.
    fn retire_if_unwatched(&self, key: &str, stream: &Arc<Stream>) -> bool {
        let mut streams = self.streams.lock().unwrap_or_else(|p| p.into_inner());
        if stream.events.receiver_count() > 0 {
            return false;
        }
        if streams.get(key).is_some_and(|s| Arc::ptr_eq(s, stream)) {
            streams.remove(key);
        }
        true
    }

    fn end(&self, key: &str, stream: &Arc<Stream>, reason: DeviceStreamEnd) {
        let mut streams = self.streams.lock().unwrap_or_else(|p| p.into_inner());
        if streams.get(key).is_some_and(|s| Arc::ptr_eq(s, stream)) {
            streams.remove(key);
        }
        stream.events.send_replace(StreamEvent::Ended(reason));
    }

    async fn capture_loop(self: Arc<Self>, target: Target, stream: Arc<Stream>) {
        let key = target.key().to_owned();
        let mut settings = self.settings.subscribe();
        let mut failures = 0;
        let mut seq = 0;
        let mut last_print = None;
        loop {
            if self.retire_if_unwatched(&key, &stream) {
                return;
            }
            if !settings.borrow_and_update().enabled {
                self.end(&key, &stream, DeviceStreamEnd::TurnedOff);
                return;
            }
            let started = Instant::now();
            match capture(&target).await {
                Ok(still) => {
                    failures = 0;
                    self.remember_screen(&key, &still);
                    if last_print != Some(still.fingerprint) {
                        last_print = Some(still.fingerprint);
                        seq += 1;
                        stream.events.send_replace(StreamEvent::Still {
                            seq,
                            still: Arc::new(still),
                        });
                    }
                }
                Err(error) => {
                    failures += 1;
                    tracing::debug!(device = %key, %error, failures, "a device capture failed");
                    if failures >= FAILURES_BEFORE_END {
                        let gone = !self
                            .list()
                            .await
                            .devices
                            .iter()
                            .any(|d| d.id == key && d.state == DeviceState::Running);
                        let reason = if gone {
                            DeviceStreamEnd::DeviceGone
                        } else {
                            DeviceStreamEnd::Failed { message: error }
                        };
                        self.end(&key, &stream, reason);
                        return;
                    }
                }
            }
            let next = started + self.timing.interval;
            tokio::select! {
                () = tokio::time::sleep_until(next.into()) => {}
                () = stream.wake.notified() => {
                    // An input landed: take the next still soon, so the
                    // screen answers the tap, but give the device a moment
                    // to draw it.
                    tokio::time::sleep(Duration::from_millis(80)).await;
                }
                () = stream.events.closed() => {}
                _ = settings.changed() => {}
            }
        }
    }
}

fn input_error(error: InputError) -> ProtoError {
    let (message, hint) = match error {
        InputError::OutOfRange => (
            "The position is outside the screen",
            "Send 0 to 1 across and down",
        ),
        InputError::Duration => (
            "A swipe takes 50 ms to 5 s",
            "Send a duration in that range",
        ),
        InputError::Text => (
            "Android can only type plain ASCII text this way",
            "Paste other text on the device instead",
        ),
        InputError::TooLong => (
            "The text is too long",
            "Send at most 1,000 characters at a time",
        ),
        InputError::Rotate => ("Rotate could not be sent", "Try again"),
    };
    proto(ProtoErrorCode::InvalidRequest, message, hint)
}

/// Takes one still of a running device.
async fn capture(target: &Target) -> Result<Still, String> {
    let image = match target {
        Target::Android { adb, serial } => {
            let args = ["-s", serial, "exec-out", "screencap"].map(str::to_owned);
            let raw = command::run(adb, &args, CAPTURE_TIMEOUT).await?.stdout;
            match tokio::task::spawn_blocking(move || frame::decode_raw_screencap(&raw))
                .await
                .map_err(|error| error.to_string())?
            {
                Ok(image) => image,
                // Some images write a format the raw reader does not know;
                // a PNG always works, only slower.
                Err(_) => {
                    let args = ["-s", serial, "exec-out", "screencap", "-p"].map(str::to_owned);
                    let png = command::run(adb, &args, CAPTURE_TIMEOUT).await?.stdout;
                    tokio::task::spawn_blocking(move || image::load_from_memory(&png))
                        .await
                        .map_err(|error| error.to_string())?
                        .map_err(|error| format!("the screenshot could not be read: {error}"))?
                }
            }
        }
        Target::Ios { xcrun, udid } => {
            let file = tempfile::Builder::new()
                .prefix("rein-device-")
                .suffix(".jpg")
                .tempfile()
                .map_err(|error| format!("no room for a screenshot: {error}"))?;
            let args = vec![
                "simctl".to_owned(),
                "io".to_owned(),
                udid.clone(),
                "screenshot".to_owned(),
                "--type=jpeg".to_owned(),
                file.path().to_string_lossy().into_owned(),
            ];
            command::run(xcrun, &args, CAPTURE_TIMEOUT).await?;
            let bytes = tokio::fs::read(file.path())
                .await
                .map_err(|error| format!("the screenshot could not be read: {error}"))?;
            tokio::task::spawn_blocking(move || image::load_from_memory(&bytes))
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| format!("the screenshot could not be read: {error}"))?
        }
    };
    tokio::task::spawn_blocking(move || frame::encode_still(image))
        .await
        .map_err(|error| error.to_string())?
}

/// Starts a long-lived program (the emulator) that outlives this request
/// and a daemon restart, and reaps it when it exits.
fn spawn_detached(program: &Path, args: &[String]) -> Result<(), String> {
    let mut command = tokio::process::Command::new(program);
    command
        .args(args)
        .stdin(std::process::Stdio::null())
        .stdout(std::process::Stdio::null())
        .stderr(std::process::Stdio::null())
        .kill_on_drop(false);
    #[cfg(unix)]
    command.process_group(0);
    #[cfg(windows)]
    {
        const CREATE_NEW_PROCESS_GROUP: u32 = 0x0000_0200;
        const CREATE_NO_WINDOW: u32 = 0x0800_0000;
        command.creation_flags(CREATE_NEW_PROCESS_GROUP | CREATE_NO_WINDOW);
    }
    let mut child = command
        .spawn()
        .map_err(|error| format!("the emulator could not start: {error}"))?;
    tokio::spawn(async move {
        let _ = child.wait().await;
    });
    Ok(())
}

/// One watch's forwarder and the credit its client returns.
type Watching = (JoinHandle<()>, watch::Sender<u64>);

/// The device screens one connection watches. Closing or dropping it ends
/// every watch, and with the last watcher the device's capture loop.
pub(crate) struct ConnectionDevices {
    tx: mpsc::Sender<Outbound>,
    next_stream: AtomicU32,
    watches: Mutex<HashMap<u32, Watching>>,
}

/// Watches one connection may hold at once.
const MAX_WATCHES: usize = 8;

impl ConnectionDevices {
    pub(crate) fn new(tx: mpsc::Sender<Outbound>) -> Self {
        Self {
            tx,
            next_stream: AtomicU32::new(1),
            watches: Mutex::new(HashMap::new()),
        }
    }

    /// Starts forwarding a device's stills on a new stream id.
    pub(crate) fn start(&self, events: watch::Receiver<StreamEvent>) -> Result<u32, ProtoError> {
        let mut watches = self.watches.lock().unwrap_or_else(|p| p.into_inner());
        watches.retain(|_, (task, _)| !task.is_finished());
        if watches.len() >= MAX_WATCHES {
            return Err(proto(
                ProtoErrorCode::RateLimited,
                "Too many device screens are open here",
                "Close one, then try again",
            ));
        }
        let stream_id = self.next_stream.fetch_add(1, Ordering::Relaxed);
        let (acks, acked) = watch::channel(0);
        let task = tokio::spawn(forward(stream_id, events, acked, self.tx.clone()));
        watches.insert(stream_id, (task, acks));
        Ok(stream_id)
    }

    /// The client drew stills up to `seq` on `stream_id`.
    pub(crate) fn ack(&self, stream_id: u32, seq: u64) {
        if let Some((_, acks)) = self
            .watches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&stream_id)
        {
            acks.send_if_modified(|acked| {
                let newer = seq > *acked;
                if newer {
                    *acked = seq;
                }
                newer
            });
        }
    }

    /// Ends one watch.
    pub(crate) fn stop(&self, stream_id: u32) {
        if let Some((task, _)) = self
            .watches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&stream_id)
        {
            task.abort();
        }
    }

    /// Ends every watch.
    pub(crate) fn close(&self) {
        for (_, (task, _)) in self
            .watches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
        {
            task.abort();
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn open_count(&self) -> usize {
        let mut watches = self.watches.lock().unwrap_or_else(|p| p.into_inner());
        watches.retain(|_, (task, _)| !task.is_finished());
        watches.len()
    }
}

impl Drop for ConnectionDevices {
    fn drop(&mut self) {
        self.close();
    }
}

/// Sends a stream's newest still whenever the client has room for it, and
/// its end once it ends.
async fn forward(
    stream_id: u32,
    mut events: watch::Receiver<StreamEvent>,
    mut acked: watch::Receiver<u64>,
    tx: mpsc::Sender<Outbound>,
) {
    let mut sent: u64 = 0;
    // The current value counts as unseen, so a watcher that joins a running
    // loop gets its newest still at once.
    events.mark_changed();
    loop {
        if events.changed().await.is_err() {
            return;
        }
        // Wait until the client has drawn enough of what it was sent, but
        // never past the stream's end: that is always delivered.
        loop {
            if matches!(*events.borrow(), StreamEvent::Ended(_))
                || sent.saturating_sub(*acked.borrow_and_update()) < STILLS_IN_FLIGHT
            {
                break;
            }
            tokio::select! {
                changed = acked.changed() => if changed.is_err() { return },
                changed = events.changed() => if changed.is_err() { return },
            }
        }
        let event = events.borrow_and_update().clone();
        match event {
            StreamEvent::Waiting => {}
            StreamEvent::Still { still, .. } => {
                sent += 1;
                let frame = BinaryFrame {
                    kind: BinaryKind::DeviceFrame,
                    stream_id,
                    seq: sent,
                    payload: still.jpeg.clone(),
                };
                if tx.send(Outbound::Binary(frame.encode())).await.is_err() {
                    return;
                }
            }
            StreamEvent::Ended(reason) => {
                let text =
                    serde_json::to_string(&ServerFrame::DeviceStreamEnded { stream_id, reason })
                        .expect("a stream end serialises");
                let _ = tx.send(Outbound::Text(text)).await;
                return;
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
