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
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rein_protocol::{
    BinaryFrame, BinaryKind, DEVICE_MAX_FPS, DeviceInput, DeviceKind, DevicePlatform, DeviceState,
    DeviceStreamEnd, DeviceSummary, ProtoError, ProtoErrorCode, ServerFrame,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast, mpsc, oneshot, watch};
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
/// How long an agent's start waits for the device to finish booting. A cold
/// emulator takes a minute or two.
const BOOTED_TIMEOUT: Duration = Duration::from_secs(180);
/// Captures in a row that may fail before a stream ends.
const FAILURES_BEFORE_END: u32 = 3;
/// Stills one connection may have in flight on one stream before it says it
/// drew them.
const STILLS_IN_FLIGHT: u64 = 2;
/// How long after an input the next still waits, so the device can draw
/// what the input did.
const WAKE_SETTLE: Duration = Duration::from_millis(80);
/// Inputs that may wait for one device before more are refused.
const INPUT_QUEUE: usize = 64;
/// How long a device's input queue waits for more before it goes.
const INPUT_IDLE: Duration = Duration::from_secs(30);
/// How long a watch may go without the client drawing its first still
/// before the daemon ends it: the client gave up on the watch (its request
/// timed out) and will never close it.
const UNCLAIMED_AFTER: Duration = Duration::from_secs(30);

/// The file in the data folder that holds the Labs switches. Not
/// `devices.json`: that is the paired-device registry
/// ([`crate::config::Config::devices_path`]).
pub const SETTINGS_FILE: &str = "device-tools.json";

/// Who sends an input, which decides the switches it needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOrigin {
    /// A person in the Device tab: Devices must be on.
    Person,
    /// An agent's `device_*` tool: Devices and Agents can use devices.
    Agent,
}

/// One queued input and where its answer goes.
type InputJob = (
    DeviceInput,
    InputOrigin,
    oneshot::Sender<Result<(), ProtoError>>,
);

/// The Labs switches, stored in [`SETTINGS_FILE`].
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

/// One tool whose devices a listing reports.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
enum ListSource {
    /// `adb devices`: phones and running emulators.
    Adb,
    /// `emulator -list-avds`: emulators that can start.
    Avds,
    /// `xcrun simctl list`: Simulators.
    Simctl,
}

/// What the newest listing said about one device.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Known {
    platform: DevicePlatform,
    state: DeviceState,
    kind: DeviceKind,
    /// For an emulator listed only from `adb`'s last good answer, because
    /// this listing's `adb devices` failed: the AVD its serial ran then.
    /// An emulator's serial is its console port, which the next emulator to
    /// start can take, so until a listing works again a stop or an input
    /// first asks the serial which AVD it runs now and goes ahead only on
    /// the same answer.
    unconfirmed: Option<Option<String>>,
}

/// A running device, as the commands address it.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Target {
    Android {
        adb: PathBuf,
        serial: String,
        /// A phone, not an emulator: some inputs are refused on it.
        physical: bool,
    },
    Ios {
        xcrun: PathBuf,
        udid: String,
    },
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
    /// Forwarders that have a new still waiting and no room to send it.
    /// While every watcher is full a capture would be thrown away, so the
    /// loop skips it.
    full: AtomicUsize,
}

/// One watcher's hold on a device's capture loop.
pub struct Subscription {
    events: watch::Receiver<StreamEvent>,
    stream: Arc<Stream>,
}

impl Subscription {
    /// The loop's events.
    pub fn events(&self) -> &watch::Receiver<StreamEvent> {
        &self.events
    }
}

/// Counts a forwarder as full while it lives.
struct Full<'a>(&'a Stream);

impl<'a> Full<'a> {
    fn enter(stream: &'a Stream) -> Self {
        stream.full.fetch_add(1, Ordering::SeqCst);
        Self(stream)
    }
}

impl Drop for Full<'_> {
    fn drop(&mut self) {
        self.0.full.fetch_sub(1, Ordering::SeqCst);
    }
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
    /// Each change of the switches and its revision, for every
    /// connection's forwarder.
    changes: broadcast::Sender<(DeviceSettings, u64)>,
    /// Counts the changes since the daemon started; written with the
    /// settings, under `settings_write`.
    revision: AtomicU64,
    settings_write: Mutex<()>,
    streams: Mutex<HashMap<String, Arc<Stream>>>,
    /// Each device's screen size in device pixels, from its newest still.
    screens: Mutex<HashMap<String, (u32, u32)>>,
    /// What the newest listing said about each device, by id; input and
    /// watches only reach a device a listing named.
    known: Mutex<HashMap<String, Known>>,
    /// What each tool listed the last time it answered. A tool that fails
    /// or times out for a moment (adb's server restarting, `simctl` while
    /// Xcode boots a Simulator) lists these again, beside its error, instead
    /// of emptying its platform and making input to a running device fail.
    last_good: Mutex<HashMap<ListSource, Vec<DeviceSummary>>>,
    /// Each device's input queue, so inputs run one at a time, in the order
    /// they arrived, from every client and agent. The number tells a queue
    /// that went idle whether the entry is still its own.
    inputs: Mutex<HashMap<String, (u64, mpsc::Sender<InputJob>)>>,
    next_queue: AtomicU64,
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

fn agents_off() -> ProtoError {
    proto(
        ProtoErrorCode::Forbidden,
        "Agents can't use devices on this computer",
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
        let settings_path = data_dir.join(SETTINGS_FILE);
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
            revision: AtomicU64::new(0),
            settings_write: Mutex::new(()),
            streams: Mutex::new(HashMap::new()),
            screens: Mutex::new(HashMap::new()),
            known: Mutex::new(HashMap::new()),
            last_good: Mutex::new(HashMap::new()),
            inputs: Mutex::new(HashMap::new()),
            next_queue: AtomicU64::new(0),
        })
    }

    /// The Labs switches.
    pub fn settings(&self) -> DeviceSettings {
        *self.settings.borrow()
    }

    /// The Labs switches and the number of the change that set them, read
    /// together.
    pub fn versioned(&self) -> (DeviceSettings, u64) {
        let _write = self
            .settings_write
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        (self.settings(), self.revision.load(Ordering::SeqCst))
    }

    /// Whether the agents rein runs here see the `device_*` tools.
    pub fn agent_tools_enabled(&self) -> bool {
        let settings = self.settings();
        settings.enabled && settings.agent_tools
    }

    /// Changes the Labs switches and answers what they are now, with the
    /// change's revision. Turning Devices off ends every stream.
    pub fn set_settings(
        &self,
        enabled: Option<bool>,
        agent_tools: Option<bool>,
    ) -> Result<(DeviceSettings, u64), String> {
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
        let revision = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
        self.settings.send_replace(next);
        let _ = self.changes.send((next, revision));
        Ok((next, revision))
    }

    /// Each later change of the switches, with its revision.
    pub fn subscribe(&self) -> broadcast::Receiver<(DeviceSettings, u64)> {
        self.changes.subscribe()
    }

    /// The switches `origin` needs, read now. Checked again after every
    /// wait (a listing, a tool) and before every command, so turning a
    /// switch off stops whatever had not run yet.
    fn require_allowed(&self, origin: InputOrigin) -> Result<(), ProtoError> {
        let settings = self.settings();
        if !settings.enabled {
            Err(turned_off())
        } else if origin == InputOrigin::Agent && !settings.agent_tools {
            Err(agents_off())
        } else {
            Ok(())
        }
    }

    /// Runs one listing tool, unless Devices went off in the meantime.
    async fn list_tool(
        &self,
        program: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<command::ToolOutput, String> {
        if !self.settings().enabled {
            return Err("Devices was turned off".into());
        }
        command::run(program, args, timeout).await
    }

    /// Lists the tools and devices. Runs nothing while Devices is off, and
    /// nothing more once it goes off part-way; such a listing is empty.
    pub async fn list(&self) -> Listing {
        if !self.settings().enabled {
            self.last_good
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clear();
            return Listing::default();
        }
        // Emulators listed from `adb`'s last good answer, by serial, with
        // the AVD each ran (see [`Known::unconfirmed`]).
        let mut unconfirmed: HashMap<String, Option<String>> = HashMap::new();
        let tools = Toolchain::detect(&self.env);
        let mut listing = Listing {
            tools: tools.clone(),
            ..Listing::default()
        };
        if let Some(adb) = &tools.adb {
            self.list_android(
                adb,
                tools.emulator.as_deref(),
                &mut listing,
                &mut unconfirmed,
            )
            .await;
        } else {
            self.forget(ListSource::Adb);
            self.forget(ListSource::Avds);
        }
        if let Some(xcrun) = &tools.xcrun {
            let args = ["simctl", "list", "-j", "devices"].map(str::to_owned);
            let listed = self
                .list_tool(xcrun, &args, LIST_TIMEOUT)
                .await
                .and_then(|output| parse::simctl_devices(&output.text()));
            let (devices, _) = self.settle(ListSource::Simctl, listed, &mut listing.problems);
            listing.devices.extend(devices);
        } else {
            self.forget(ListSource::Simctl);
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
        if !self.settings().enabled {
            return Listing::default();
        }
        *self.known.lock().unwrap_or_else(|p| p.into_inner()) = listing
            .devices
            .iter()
            .map(|d| {
                let known = Known {
                    platform: d.platform,
                    state: d.state,
                    kind: d.kind,
                    unconfirmed: unconfirmed.remove(&d.id),
                };
                (d.id.clone(), known)
            })
            .collect();
        listing
    }

    /// What `source` lists this time: what it found, remembered as its last
    /// good answer, or after a failure its last good answer again, with the
    /// failure in `problems`. The flag says whether the tool answered.
    fn settle(
        &self,
        source: ListSource,
        listed: Result<Vec<DeviceSummary>, String>,
        problems: &mut Vec<String>,
    ) -> (Vec<DeviceSummary>, bool) {
        let mut last_good = self.last_good.lock().unwrap_or_else(|p| p.into_inner());
        match listed {
            Ok(devices) => {
                last_good.insert(source, devices.clone());
                (devices, true)
            }
            Err(error) => {
                problems.push(error);
                (last_good.get(&source).cloned().unwrap_or_default(), false)
            }
        }
    }

    /// After `id` was stopped: its tool's last good answer no longer lists
    /// it as running, so a listing that fails next cannot bring it back (and
    /// hide its AVD from Start). A Simulator stays listed, off; an emulator
    /// is gone from `adb`, and its AVD is offered again.
    fn stopped(&self, id: &str) {
        let mut last_good = self.last_good.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(devices) = last_good.get_mut(&ListSource::Adb) {
            devices.retain(|device| device.id != id);
        }
        if let Some(devices) = last_good.get_mut(&ListSource::Simctl) {
            for device in devices.iter_mut().filter(|device| device.id == id) {
                device.state = DeviceState::Off;
                device.accepts_input = false;
            }
        }
    }

    /// Forgets what `source` listed: its tool is gone.
    fn forget(&self, source: ListSource) {
        self.last_good
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&source);
    }

    async fn list_android(
        &self,
        adb: &Path,
        emulator: Option<&Path>,
        listing: &mut Listing,
        unconfirmed: &mut HashMap<String, Option<String>>,
    ) {
        let listed = self.list_adb(adb).await;
        let (devices, answered) = self.settle(ListSource::Adb, listed, &mut listing.problems);
        if !answered {
            unconfirmed.extend(
                devices
                    .iter()
                    .filter(|device| device.kind == DeviceKind::Emulator)
                    .map(|device| (device.id.clone(), device.avd.clone())),
            );
        }
        // An AVD that runs is listed once, as its emulator.
        let running_avds: Vec<String> = devices
            .iter()
            .filter_map(|device| device.avd.clone())
            .collect();
        listing.devices.extend(devices);
        let Some(emulator) = emulator else {
            self.forget(ListSource::Avds);
            return;
        };
        let listed = self
            .list_tool(emulator, &["-list-avds".to_owned()], LIST_TIMEOUT)
            .await
            .map(|output| {
                parse::avd_names(&output.text())
                    .into_iter()
                    .map(|name| DeviceSummary {
                        id: format!("avd:{name}"),
                        name: name.replace('_', " "),
                        platform: DevicePlatform::Android,
                        kind: DeviceKind::Emulator,
                        state: DeviceState::Off,
                        os_version: None,
                        accepts_input: false,
                        avd: Some(name),
                    })
                    .collect()
            });
        let (avds, _) = self.settle(ListSource::Avds, listed, &mut listing.problems);
        listing.devices.extend(avds.into_iter().filter(|avd| {
            avd.avd
                .as_ref()
                .is_none_or(|name| !running_avds.contains(name))
        }));
    }

    /// The devices `adb` reaches, each running one asked for its details.
    async fn list_adb(&self, adb: &Path) -> Result<Vec<DeviceSummary>, String> {
        let args = ["devices", "-l"].map(str::to_owned);
        let output = self.list_tool(adb, &args, LIST_TIMEOUT).await?;
        let mut devices = Vec::new();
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
                avd: None,
            };
            if device.state == DeviceState::Running {
                let props = self
                    .list_tool(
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
                    let args = ["-s", &device.serial, "emu", "avd", "name"].map(str::to_owned);
                    if let Some(name) = self
                        .list_tool(adb, &args, QUERY_TIMEOUT)
                        .await
                        .ok()
                        .and_then(|output| parse::emu_avd_name(&output.text()))
                    {
                        summary.name = name.replace('_', " ");
                        summary.avd = Some(name);
                    }
                }
            }
            devices.push(summary);
        }
        Ok(devices)
    }

    /// The running device `id` names, from the newest listing or a fresh
    /// one, for something `origin` asked for.
    async fn target(&self, id: &str, origin: InputOrigin) -> Result<Target, ProtoError> {
        self.require_allowed(origin)?;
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
            .cloned();
        let known = match cached {
            Some(known) if known.state == DeviceState::Running => known,
            _ => {
                self.list().await;
                self.known
                    .lock()
                    .unwrap_or_else(|p| p.into_inner())
                    .get(id)
                    .cloned()
                    .ok_or_else(not_found)?
            }
        };
        let Known {
            platform,
            state,
            kind,
            unconfirmed,
        } = known;
        // A listing can take seconds: a switch may have gone off since.
        self.require_allowed(origin)?;
        if state != DeviceState::Running {
            return Err(proto(
                ProtoErrorCode::Conflict,
                "The device is not running",
                "Start it, then try again",
            ));
        }
        let tools = Toolchain::detect(&self.env);
        match platform {
            DevicePlatform::Android => {
                let adb = tools
                    .adb
                    .ok_or_else(|| tool_failed("adb is no longer installed".into()))?;
                if let Some(expected) = unconfirmed {
                    self.confirm_emulator(&adb, id, expected.as_deref()).await?;
                    self.require_allowed(origin)?;
                }
                Ok(Target::Android {
                    adb,
                    serial: id.to_owned(),
                    physical: kind == DeviceKind::Physical,
                })
            }
            DevicePlatform::Ios => Ok(Target::Ios {
                xcrun: tools
                    .xcrun
                    .ok_or_else(|| tool_failed("xcrun is no longer installed".into()))?,
                udid: id.to_owned(),
            }),
        }
    }

    /// Asks emulator `serial` which AVD it runs, and refuses unless it is
    /// `expected`: the serial came from a listing that failed, and another
    /// emulator may have taken it since (see [`Known::unconfirmed`]).
    async fn confirm_emulator(
        &self,
        adb: &Path,
        serial: &str,
        expected: Option<&str>,
    ) -> Result<(), ProtoError> {
        let args = ["-s", serial, "emu", "avd", "name"].map(str::to_owned);
        let running = command::run(adb, &args, QUERY_TIMEOUT)
            .await
            .ok()
            .and_then(|output| parse::emu_avd_name(&output.text()));
        match (expected, running) {
            (Some(expected), Some(running)) if expected == running => Ok(()),
            _ => Err(proto(
                ProtoErrorCode::Conflict,
                "rein can't confirm which emulator this is: adb did not list the devices",
                "List the devices again",
            )),
        }
    }

    /// Starts an AVD (`avd:<name>`) or boots a Simulator.
    pub async fn start(&self, id: &str, origin: InputOrigin) -> Result<(), ProtoError> {
        self.require_allowed(origin)?;
        if let Some(name) = id.strip_prefix("avd:") {
            return self.start_avd(name, origin).await;
        }
        let listing = self.list().await;
        self.require_allowed(origin)?;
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
        self.require_allowed(origin)?;
        command::run(&xcrun, &args, BOOT_TIMEOUT)
            .await
            .map(|_| ())
            .map_err(tool_failed)
    }

    /// [`Self::start`], then waits until the device has booted. Answers the
    /// running device: an AVD (`avd:<name>`) runs under an id of its own
    /// (`emulator-5554`). One that already runs is answered at once.
    pub async fn start_and_wait(
        &self,
        id: &str,
        origin: InputOrigin,
    ) -> Result<DeviceSummary, ProtoError> {
        let avd = id.strip_prefix("avd:");
        let until = Instant::now() + BOOTED_TIMEOUT;
        let mut started = false;
        loop {
            self.require_allowed(origin)?;
            let device = self
                .list()
                .await
                .devices
                .into_iter()
                .find(|device| match avd {
                    Some(name) => device.id != id && device.avd.as_deref() == Some(name),
                    None => device.id == id,
                });
            // The listing can take seconds: a switch may have gone off.
            self.require_allowed(origin)?;
            match device {
                Some(device) if device.state == DeviceState::Running => return Ok(device),
                Some(device) if device.state == DeviceState::Booting => {}
                _ if started => {}
                _ => {
                    self.start(id, origin).await?;
                    started = true;
                }
            }
            if Instant::now() >= until {
                return Err(proto(
                    ProtoErrorCode::Internal,
                    "The device did not finish starting in time",
                    "It may still be starting: list the devices again in a while",
                ));
            }
            // Eight capture intervals: every two seconds.
            tokio::time::sleep(self.timing.interval * 8).await;
        }
    }

    async fn start_avd(&self, name: &str, origin: InputOrigin) -> Result<(), ProtoError> {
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
        // Listing the AVDs took a while: the switch may have gone off.
        self.require_allowed(origin)?;
        spawn_detached(&emulator, &args).map_err(tool_failed)
    }

    /// Stops a running emulator or Simulator.
    pub async fn stop(&self, id: &str, origin: InputOrigin) -> Result<(), ProtoError> {
        let target = self.target(id, origin).await?;
        let (program, args) = match &target {
            Target::Android { adb, serial, .. } => {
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
        self.require_allowed(origin)?;
        command::run(program, &args, LIST_TIMEOUT)
            .await
            .map_err(tool_failed)?;
        self.known
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        self.stopped(id);
        Ok(())
    }

    /// Queues one input for a running Android device and answers once it
    /// ran. The input joins the device's queue when this is called, not when
    /// the future is first polled, so callers that call in order are served
    /// in order: one input at a time per device, for every client and agent.
    pub fn input(
        self: &Arc<Self>,
        id: &str,
        input: DeviceInput,
        origin: InputOrigin,
    ) -> impl Future<Output = Result<(), ProtoError>> + Send + 'static {
        let (done, answer) = oneshot::channel();
        let queued = self.enqueue_input(id, (input, origin, done));
        async move {
            queued?;
            answer.await.unwrap_or_else(|_| {
                Err(proto(
                    ProtoErrorCode::Internal,
                    "The input was dropped",
                    "Try again",
                ))
            })
        }
    }

    fn enqueue_input(self: &Arc<Self>, id: &str, job: InputJob) -> Result<(), ProtoError> {
        // Checked here too, so a refusal costs no queue.
        self.require_allowed(job.1)?;
        if !parse::plausible_id(id) {
            return Err(proto(
                ProtoErrorCode::NotFound,
                format!("No device \"{id}\" on this computer"),
                "List the devices again",
            ));
        }
        let mut queues = self.inputs.lock().unwrap_or_else(|p| p.into_inner());
        let job = match queues.get(id) {
            Some((_, jobs)) => match jobs.try_send(job) {
                Ok(()) => return Ok(()),
                Err(mpsc::error::TrySendError::Full(_)) => {
                    return Err(proto(
                        ProtoErrorCode::RateLimited,
                        "The device is still busy with earlier input",
                        "Wait a moment, then try again",
                    ));
                }
                Err(mpsc::error::TrySendError::Closed(job)) => job,
            },
            None => job,
        };
        let (jobs, queue) = mpsc::channel(INPUT_QUEUE);
        let _ = jobs.try_send(job);
        let number = self.next_queue.fetch_add(1, Ordering::Relaxed);
        queues.insert(id.to_owned(), (number, jobs));
        drop(queues);
        tokio::spawn(Arc::clone(self).input_queue(id.to_owned(), number, queue));
        Ok(())
    }

    /// Runs one device's inputs, one at a time, until it has been idle a
    /// while.
    async fn input_queue(
        self: Arc<Self>,
        id: String,
        number: u64,
        mut queue: mpsc::Receiver<InputJob>,
    ) {
        loop {
            match tokio::time::timeout(INPUT_IDLE, queue.recv()).await {
                Ok(Some((input, origin, done))) => {
                    let result = self.run_input(&id, &input, origin).await;
                    let _ = done.send(result);
                }
                Ok(None) => return,
                Err(_) => {
                    // Sends happen under this lock, so an empty queue here
                    // stays empty once its entry is gone.
                    let mut queues = self.inputs.lock().unwrap_or_else(|p| p.into_inner());
                    if queue.is_empty() {
                        if queues.get(&id).is_some_and(|(n, _)| *n == number) {
                            queues.remove(&id);
                        }
                        return;
                    }
                }
            }
        }
    }

    /// Sends one input, checking the switches before every command.
    async fn run_input(
        &self,
        id: &str,
        input: &DeviceInput,
        origin: InputOrigin,
    ) -> Result<(), ProtoError> {
        let target = self.target(id, origin).await?;
        let Target::Android {
            adb,
            serial,
            physical,
        } = &target
        else {
            return Err(proto(
                ProtoErrorCode::Unsupported,
                "iOS Simulators are view-only in rein for now",
                "Use the Simulator app on that Mac to tap and type",
            ));
        };
        let calls = if matches!(input, DeviceInput::Rotate) {
            // Rotating turns auto-rotate off, which a person's own phone
            // would keep long after rein; an emulator is rein's to turn.
            if *physical {
                return Err(proto(
                    ProtoErrorCode::Unsupported,
                    "rein rotates emulators only",
                    "Turn the phone itself to rotate it",
                ));
            }
            self.require_allowed(origin)?;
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
                    let allowed = || self.require_allowed(origin).map_err(|e| e.message);
                    let still = capture(&target, &mut false, &allowed)
                        .await
                        .map_err(tool_failed)?;
                    self.remember_screen(serial, &still);
                    (still.screen_width, still.screen_height)
                }
            };
            command::android_input(input, width, height).map_err(input_error)?
        };
        let mut result = Ok(());
        for words in calls {
            // A switch turned off part-way stops the rest of this input.
            if let Err(error) = self.require_allowed(origin) {
                result = Err(error);
                break;
            }
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            if let Err(error) =
                command::run(adb, &command::adb_shell(serial, &words), INPUT_TIMEOUT).await
            {
                result = Err(tool_failed(error));
                break;
            }
        }
        if let Some(stream) = self
            .streams
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(serial)
        {
            stream.wake.notify_one();
        }
        result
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

    /// Takes one still now, for an agent's screenshot. A still taken while
    /// agent access went off is withheld.
    pub async fn screenshot(&self, id: &str) -> Result<Still, ProtoError> {
        let origin = InputOrigin::Agent;
        let target = self.target(id, origin).await?;
        let allowed = || self.require_allowed(origin).map_err(|e| e.message);
        let captured = capture(&target, &mut false, &allowed).await;
        self.require_allowed(origin)?;
        let still = captured.map_err(tool_failed)?;
        self.remember_screen(target.key(), &still);
        Ok(still)
    }

    /// Follows a running device's screen. The capture loop starts with the
    /// first watcher and ends after the last.
    pub async fn watch(self: &Arc<Self>, id: &str) -> Result<Subscription, ProtoError> {
        let target = self.target(id, InputOrigin::Person).await?;
        let mut streams = self.streams.lock().unwrap_or_else(|p| p.into_inner());
        if let Some(stream) = streams.get(target.key()) {
            return Ok(Subscription {
                events: stream.events.subscribe(),
                stream: Arc::clone(stream),
            });
        }
        let stream = Arc::new(Stream {
            events: watch::Sender::new(StreamEvent::Waiting),
            wake: Notify::new(),
            full: AtomicUsize::new(0),
        });
        let events = stream.events.subscribe();
        streams.insert(target.key().to_owned(), Arc::clone(&stream));
        drop(streams);
        tokio::spawn(Arc::clone(self).capture_loop(target, Arc::clone(&stream)));
        Ok(Subscription { events, stream })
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
        // A device whose raw screenshot the reader refused gets a PNG from
        // then on, instead of every capture trying both.
        let mut png_only = false;
        loop {
            if self.retire_if_unwatched(&key, &stream) {
                return;
            }
            if !settings.borrow_and_update().enabled {
                self.end(&key, &stream, DeviceStreamEnd::TurnedOff);
                return;
            }
            let started = Instant::now();
            // Every watcher already has a still waiting for room: a new one
            // would only replace it unseen.
            let watchers = stream.events.receiver_count();
            let all_full = watchers > 0 && stream.full.load(Ordering::SeqCst) >= watchers;
            let allowed = || {
                if self.settings().enabled {
                    Ok(())
                } else {
                    Err("Devices was turned off".to_owned())
                }
            };
            let captured = if all_full {
                None
            } else {
                Some(capture(&target, &mut png_only, &allowed).await)
            };
            match captured {
                None => {}
                Some(captured) => match captured {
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
                },
            }
            // Captures start at most once per interval, whatever wakes the
            // loop: the rate is a promise to the device and the link.
            let next = started + self.timing.interval;
            tokio::select! {
                () = tokio::time::sleep_until(next.into()) => {}
                () = stream.wake.notified() => {
                    // An input landed: take the next still soon, so the
                    // screen answers the tap, but give the device a moment
                    // to draw it.
                    let settle = (Instant::now() + WAKE_SETTLE).max(next);
                    tokio::time::sleep_until(settle.into()).await;
                }
                () = stream.events.closed() => {}
                _ = settings.changed() => {
                    if settings.borrow().enabled {
                        tokio::time::sleep_until(next.into()).await;
                    }
                }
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

/// Takes one still of a running device. `png_only` says the raw reader
/// already refused this device's screenshots; a refusal here sets it.
/// `allowed` is asked before each command, so a switch turned off during the
/// first stops the retry.
async fn capture(
    target: &Target,
    png_only: &mut bool,
    allowed: &(dyn Fn() -> Result<(), String> + Sync),
) -> Result<Still, String> {
    let image = match target {
        Target::Android { adb, serial, .. } => {
            let raw = if *png_only {
                None
            } else {
                allowed()?;
                let args = ["-s", serial, "exec-out", "screencap"].map(str::to_owned);
                let raw = command::run(adb, &args, CAPTURE_TIMEOUT).await?.stdout;
                tokio::task::spawn_blocking(move || frame::decode_raw_screencap(&raw))
                    .await
                    .map_err(|error| error.to_string())?
                    .ok()
            };
            match raw {
                Some(image) => image,
                // Some images write a format the raw reader does not know;
                // a PNG always works, only slower.
                None => {
                    *png_only = true;
                    allowed()?;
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
            allowed()?;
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

/// One watch's forwarder, the credit its client returns, and the newest
/// seq sent, which bounds that credit.
struct Watching {
    task: JoinHandle<()>,
    acks: watch::Sender<u64>,
    sent: Arc<AtomicU64>,
}

/// Lets a watch's stills flow once its reply is queued, so the client knows
/// the stream id before the first still arrives. Dropping it unopened ends
/// the watch.
pub(crate) struct WatchGate(oneshot::Sender<()>);

impl WatchGate {
    pub(crate) fn open(self) {
        let _ = self.0.send(());
    }
}

/// The device screens one connection watches. Closing or dropping it ends
/// every watch, and with the last watcher the device's capture loop.
pub(crate) struct ConnectionDevices {
    tx: mpsc::Sender<Outbound>,
    next_stream: AtomicU32,
    watches: Mutex<HashMap<u32, Watching>>,
    unclaimed_after: Duration,
}

/// Watches one connection may hold at once.
const MAX_WATCHES: usize = 8;

impl ConnectionDevices {
    pub(crate) fn new(tx: mpsc::Sender<Outbound>) -> Self {
        Self {
            tx,
            next_stream: AtomicU32::new(1),
            watches: Mutex::new(HashMap::new()),
            unclaimed_after: UNCLAIMED_AFTER,
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn with_unclaimed_after(mut self, after: Duration) -> Self {
        self.unclaimed_after = after;
        self
    }

    /// Starts a watch on a new stream id. Nothing is sent on it until the
    /// gate opens.
    pub(crate) fn start(&self, subscription: Subscription) -> Result<(u32, WatchGate), ProtoError> {
        let mut watches = self.watches.lock().unwrap_or_else(|p| p.into_inner());
        watches.retain(|_, watching| !watching.task.is_finished());
        if watches.len() >= MAX_WATCHES {
            return Err(proto(
                ProtoErrorCode::RateLimited,
                "Too many device screens are open here",
                "Close one, then try again",
            ));
        }
        let stream_id = self.next_stream.fetch_add(1, Ordering::Relaxed);
        let (acks, acked) = watch::channel(0);
        let (gate, opened) = oneshot::channel();
        let sent = Arc::new(AtomicU64::new(0));
        let task = tokio::spawn(forward(Forward {
            stream_id,
            subscription,
            acked,
            sent: Arc::clone(&sent),
            opened,
            tx: self.tx.clone(),
            unclaimed_after: self.unclaimed_after,
        }));
        watches.insert(stream_id, Watching { task, acks, sent });
        Ok((stream_id, WatchGate(gate)))
    }

    /// Opens a watch on `device_id` and queues its reply, which `reply`
    /// writes for the stream id, ahead of any still on it.
    pub(crate) async fn open(
        &self,
        service: &Arc<DeviceService>,
        device_id: &str,
        reply: impl FnOnce(u32) -> String,
    ) -> Result<(), ProtoError> {
        let subscription = service.watch(device_id).await?;
        let (stream_id, gate) = self.start(subscription)?;
        if self.tx.send(Outbound::Text(reply(stream_id))).await.is_ok() {
            gate.open();
        }
        Ok(())
    }

    /// The client drew stills up to `seq` on `stream_id`. Credit for a
    /// still not sent yet is ignored: it would let later stills past the
    /// window.
    pub(crate) fn ack(&self, stream_id: u32, seq: u64) {
        if let Some(watching) = self
            .watches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(&stream_id)
        {
            if seq > watching.sent.load(Ordering::SeqCst) {
                return;
            }
            watching.acks.send_if_modified(|acked| {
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
        if let Some(watching) = self
            .watches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&stream_id)
        {
            watching.task.abort();
        }
    }

    /// Ends every watch.
    pub(crate) fn close(&self) {
        for (_, watching) in self
            .watches
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .drain()
        {
            watching.task.abort();
        }
    }

    #[cfg(all(test, unix))]
    pub(crate) fn open_count(&self) -> usize {
        let mut watches = self.watches.lock().unwrap_or_else(|p| p.into_inner());
        watches.retain(|_, watching| !watching.task.is_finished());
        watches.len()
    }
}

impl Drop for ConnectionDevices {
    fn drop(&mut self) {
        self.close();
    }
}

struct Forward {
    stream_id: u32,
    subscription: Subscription,
    acked: watch::Receiver<u64>,
    sent: Arc<AtomicU64>,
    opened: oneshot::Receiver<()>,
    tx: mpsc::Sender<Outbound>,
    unclaimed_after: Duration,
}

/// Resolves when a watch whose first still was sent at `since` has gone
/// unclaimed too long; never while `since` is `None`.
async fn unclaimed(since: Option<Instant>, after: Duration) {
    match since {
        Some(at) => tokio::time::sleep_until((at + after).into()).await,
        None => std::future::pending().await,
    }
}

/// Sends a stream's newest still whenever the client has room for it, and
/// its end once it ends.
async fn forward(forward: Forward) {
    let Forward {
        stream_id,
        subscription: Subscription { mut events, stream },
        mut acked,
        sent: sent_seq,
        opened,
        tx,
        unclaimed_after,
    } = forward;
    // The reply that names this stream goes first.
    if opened.await.is_err() {
        return;
    }
    let end = |reason: DeviceStreamEnd| {
        serde_json::to_string(&ServerFrame::DeviceStreamEnded { stream_id, reason })
            .expect("a stream end serialises")
    };
    let mut sent: u64 = 0;
    // When the first still went out, until the client says it drew one.
    let mut first_sent: Option<Instant> = None;
    // The current value counts as unseen, so a watcher that joins a running
    // loop gets its newest still at once.
    events.mark_changed();
    loop {
        if first_sent.is_some() && *acked.borrow() > 0 {
            first_sent = None;
        }
        tokio::select! {
            changed = events.changed() => if changed.is_err() { return },
            () = unclaimed(first_sent, unclaimed_after) => {
                if *acked.borrow() == 0 {
                    let _ = tx.send(Outbound::Text(end(DeviceStreamEnd::Failed {
                        message: "the screen was never shown".into(),
                    }))).await;
                    return;
                }
                continue;
            }
        }
        // Wait until the client has drawn enough of what it was sent, but
        // never past the stream's end: that is always delivered.
        let full = Full::enter(&stream);
        let mut waited = false;
        loop {
            if matches!(*events.borrow(), StreamEvent::Ended(_))
                || sent.saturating_sub(*acked.borrow_and_update()) < STILLS_IN_FLIGHT
            {
                break;
            }
            if first_sent.is_some() && *acked.borrow() > 0 {
                first_sent = None;
            }
            waited = true;
            tokio::select! {
                changed = acked.changed() => if changed.is_err() { return },
                changed = events.changed() => if changed.is_err() { return },
                () = unclaimed(first_sent, unclaimed_after) => {
                    if *acked.borrow() == 0 {
                        let _ = tx.send(Outbound::Text(end(DeviceStreamEnd::Failed {
                            message: "the screen was never shown".into(),
                        }))).await;
                        return;
                    }
                }
            }
        }
        drop(full);
        if waited {
            // The loop may have paused for want of room: the newest screen
            // follows the held still.
            stream.wake.notify_one();
        }
        let event = events.borrow_and_update().clone();
        match event {
            StreamEvent::Waiting => {}
            StreamEvent::Still { still, .. } => {
                sent += 1;
                sent_seq.store(sent, Ordering::SeqCst);
                let frame = BinaryFrame {
                    kind: BinaryKind::DeviceFrame,
                    stream_id,
                    seq: sent,
                    payload: still.jpeg.clone(),
                };
                if tx.send(Outbound::Binary(frame.encode())).await.is_err() {
                    return;
                }
                if sent == 1 {
                    first_sent = Some(Instant::now());
                }
            }
            StreamEvent::Ended(reason) => {
                let _ = tx.send(Outbound::Text(end(reason))).await;
                return;
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
