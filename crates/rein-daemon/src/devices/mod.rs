//! The device hub: simulators, emulators and Android phones beside a thread
//! (ADR-153).
//!
//! The daemon finds `adb`, the Android Emulator and `xcrun simctl`, lists the
//! devices they reach, starts and stops emulators and Simulators, sends input
//! and streams any running device's screen as JPEG stills. It does the same on
//! the device hosts a person added, over SSH ([`hosts`]); a device there has
//! `<host id>/<its id>` as its id everywhere in rein.
//!
//! An agent opens a device for its thread ([`DeviceService::open`]), which
//! shows it in that thread's Device tab and gives the agent a command bound
//! to it ([`agent_cli`]).
//!
//! One capture loop runs per watched device, shared by every connection that
//! watches it, and stops as soon as the last watcher leaves: a stream only
//! costs anything while someone looks at it. Each connection gets the newest
//! still only when it has drawn the one before (see [`ConnectionDevices`]),
//! so a slow link drops stills instead of queueing them.
//!
//! A person can also add device providers ([`providers`]): Expo's cloud
//! simulators and Simlock pools. Their devices are listed, watched, driven and
//! opened the same way, as `<provider id>/<device>`.
//!
//! It all sits behind Settings → Labs → **Devices**, off by default. While it
//! is off no tool runs, nothing is listed, and turning it off ends every
//! stream.

pub mod agent_cli;
pub mod command;
pub mod frame;
pub mod hosts;
pub mod ios;
pub mod parse;
pub mod providers;
pub mod toolchain;
pub mod tools;

use std::collections::{HashMap, HashSet};
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU32, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use rein_protocol::{
    BinaryFrame, BinaryKind, DEVICE_HOSTS_MAX, DEVICE_MAX_FPS, DeviceHostConfig, DeviceHostState,
    DeviceHostView, DeviceInput, DeviceKind, DeviceOpen, DevicePlatform, DeviceProviderEntry,
    DeviceProviderSetup, DeviceState, DeviceStreamEnd, DeviceSummary, ProtoError, ProtoErrorCode,
    ServerFrame, ThreadId,
};
use serde::{Deserialize, Serialize};
use tokio::sync::{Notify, broadcast, mpsc, oneshot, watch};
use tokio::task::JoinHandle;

use crate::server::Outbound;
use agent_cli::{Bind, Launcher};
use command::InputError;
use frame::Still;
use hosts::{Exec, Reach, SshHost};
use providers::{Provider, Providers, Running};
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
/// How long one input to a Simulator may take: `serve-sim` types a long text
/// key by key.
const IOS_INPUT_TIMEOUT: Duration = Duration::from_secs(40);
/// How long `serve-sim` may take to start a Simulator's server.
const IOS_SERVER_TIMEOUT: Duration = Duration::from_secs(45);
/// How long a listing waits for the device hosts. A slower one keeps going,
/// and the next listing shows what it found.
const REMOTE_WAIT: Duration = Duration::from_secs(3);
/// How long something that needs one device host waits for it.
const REMOTE_FULL_WAIT: Duration = Duration::from_secs(40);
/// How long a listing leaves a device host alone after it failed.
const REMOTE_RETRY: Duration = Duration::from_secs(30);
/// How long opening a pool's device waits for the agent's command. It goes on
/// connecting after that.
const LINK_WAIT: Duration = Duration::from_secs(25);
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
/// How long after an input's still another is taken, where stills are rare.
const TOUCHED_AGAIN: Duration = Duration::from_secs(1);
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

/// What an agent calls this computer when it names a host.
pub const LOCAL_HOST: &str = "local";

/// A device's id everywhere in rein: as its tool names it here, and after its
/// host's id and a slash on a device host. No tool's id has a slash.
pub fn full_id(host: Option<&str>, raw: &str) -> String {
    match host {
        Some(host) => format!("{host}/{raw}"),
        None => raw.to_owned(),
    }
}

/// The host and the tool's own id in a device id.
pub fn split_id(id: &str) -> (Option<&str>, &str) {
    match id.split_once('/') {
        Some((host, raw)) => (Some(host), raw),
        None => (None, id),
    }
}

/// Who sends an input, which decides the switches it needs.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InputOrigin {
    /// A person in the Device tab: Devices must be on.
    Person,
    /// An agent's `device_*` tool: Devices and Agents can use devices.
    Agent,
}

/// What a device id stood for when an input was sent. The id can be the next
/// session's, lease's, emulator's or computer's by the time the input's turn
/// comes, and that one gets nothing (see [`DeviceService::aim`]).
#[derive(Clone)]
pub(crate) struct Aim {
    /// The number of the provider's session or lease.
    run: Option<u64>,
    /// The device host, with the address it had.
    remote: Option<Arc<Remote>>,
    /// The emulator's AVD, when a listing had named it.
    avd: Option<String>,
}

impl Aim {
    /// Whether `target`, which its device's id stands for now, still is it.
    /// An emulator that can't be named any more is not.
    fn is_at(&self, target: &Target) -> bool {
        self.run == target.lease && (self.avd.is_none() || self.avd == target.avd)
    }
}

/// One queued input and where its answer goes.
struct InputJob {
    permission: Option<crate::server::Permission>,
    input: DeviceInput,
    origin: InputOrigin,
    aim: Aim,
    done: oneshot::Sender<Result<(), ProtoError>>,
}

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

/// [`SETTINGS_FILE`]'s content.
#[derive(Clone, Debug, Default, Serialize, Deserialize)]
struct SettingsFile {
    #[serde(flatten)]
    switches: DeviceSettings,
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    hosts: Vec<DeviceHostConfig>,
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
    /// The device hosts.
    pub hosts: Vec<DeviceHostView>,
}

/// What one device host's newest listing found.
#[derive(Clone, Debug, Default)]
struct RemoteState {
    /// A listing is under way.
    scanning: bool,
    /// Its tools, once it answered.
    reach: Option<Reach>,
    devices: Vec<DeviceSummary>,
    problems: Vec<String>,
    /// Why the newest listing could not reach it.
    error: Option<String>,
    /// When that listing ended.
    tried: Option<Instant>,
}

/// One device host.
struct Remote {
    config: DeviceHostConfig,
    ssh: Mutex<Option<Arc<SshHost>>>,
    state: watch::Sender<RemoteState>,
}

impl Remote {
    fn new(config: DeviceHostConfig) -> Arc<Self> {
        Arc::new(Self {
            config,
            ssh: Mutex::new(None),
            state: watch::Sender::new(RemoteState::default()),
        })
    }

    /// Hangs up and forgets what it listed.
    fn reset(&self) {
        *self.ssh.lock().unwrap_or_else(|p| p.into_inner()) = None;
        self.state.send_modify(|state| {
            *state = RemoteState {
                scanning: state.scanning,
                ..RemoteState::default()
            };
        });
    }

    fn view(&self, state: &RemoteState) -> DeviceHostView {
        DeviceHostView {
            id: self.config.id.clone(),
            label: self.config.label.clone(),
            state: match (&state.error, &state.reach) {
                (Some(_), _) => DeviceHostState::Unreachable,
                (None, Some(_)) => DeviceHostState::Ready,
                (None, None) => DeviceHostState::Connecting,
            },
            message: state.error.clone(),
            tools: state
                .reach
                .as_ref()
                .map(|reach| reach.tools.statuses())
                .unwrap_or_default(),
        }
    }
}

/// A device an agent opened for its thread: this run of it, not whatever has
/// its id later. It goes as soon as rein knows that the run ended.
struct Opened {
    /// Tells it from every other open, also a later one of the same device.
    number: u64,
    id: String,
    /// Which of a device provider's sessions or leases it is. This computer's
    /// and a device host's devices have none.
    run: Option<u64>,
    platform: DevicePlatform,
    kind: DeviceKind,
    /// The emulator's AVD: another one can take its serial.
    avd: Option<String>,
    at: Instant,
    launcher: Option<Arc<Launcher>>,
}

impl Opened {
    /// Whether a listing that began after it was opened still has it.
    /// `adb` and `simctl` say whether that tool answered.
    fn is_listed(&self, devices: &[DeviceSummary], adb: bool, simctl: bool) -> bool {
        let now = devices.iter().find(|device| device.id == self.id);
        match (self.platform, now) {
            // A phone's serial is always that phone, and nobody turns it off.
            _ if self.kind == DeviceKind::Physical => true,
            (DevicePlatform::Android, _) if !adb => true,
            (DevicePlatform::Ios, _) if !simctl => true,
            (_, None) => false,
            // Its state is no sign: a slow answer makes one look as if it
            // were starting.
            (DevicePlatform::Android, Some(now)) => {
                self.avd.is_none() || now.avd.is_none() || now.avd == self.avd
            }
            (DevicePlatform::Ios, Some(now)) => now.state == DeviceState::Running,
        }
    }
}

/// What a thread opened, for a stop on its behalf to leave alone anything
/// else that has the device's id by then.
struct Owner {
    run: Option<u64>,
    avd: Option<String>,
}

/// A device an agent opened or closed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PanelChange {
    /// The agent's thread.
    pub thread: ThreadId,
    /// The device.
    pub device: String,
    /// Whether it was opened.
    pub open: bool,
}

/// What [`DeviceService::open`] did.
#[derive(Clone, Debug)]
pub enum OpenOutcome {
    /// The device runs, and the thread's Device tab shows it.
    Open {
        /// The device, with the id it has now it runs.
        device: Box<DeviceSummary>,
        /// The thread's command for it.
        command: Option<PathBuf>,
        /// Why there is no command.
        problem: Option<String>,
        /// Other threads whose agents have it open.
        shared_with: usize,
    },
    /// It is still starting; opening it again goes on waiting.
    Starting,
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
    device: DeviceSummary,
    /// For an emulator listed only from `adb`'s last good answer, because
    /// this listing's `adb devices` failed: the AVD its serial ran then.
    /// An emulator's serial is its console port, which the next emulator to
    /// start can take, so until a listing works again a stop or an input
    /// first asks the serial which AVD it runs now and goes ahead only on
    /// the same answer.
    unconfirmed: Option<Option<String>>,
}

/// A running device, as the commands address it.
#[derive(Clone, Debug)]
struct Target {
    /// Its id in rein.
    id: String,
    /// The `adb` serial or the Simulator's UDID.
    raw: String,
    /// The computer it is on.
    reach: Reach,
    tool: TargetTool,
    /// The number of the provider's session or lease that `tool` or `reach`
    /// drives.
    lease: Option<u64>,
    /// The emulator's AVD, when a listing named it.
    avd: Option<String>,
}

#[derive(Clone, Debug)]
enum TargetTool {
    Android {
        adb: PathBuf,
        /// A phone, not an emulator: some inputs are refused on it.
        physical: bool,
    },
    Ios {
        xcrun: PathBuf,
    },
    /// A device provider's, reached over its own connection.
    Provided(Running),
}

impl Target {
    /// How long a screen nobody touches may keep its still: `usual`, or
    /// longer where each still costs something.
    fn idle_interval(&self, usual: Duration) -> Duration {
        match &self.tool {
            TargetTool::Provided(running) => running.idle_interval().unwrap_or(usual).max(usual),
            _ => usual,
        }
    }

    /// A device provider's running device. A pool's emulator takes the same
    /// `adb` commands as any other, only run on its worker.
    fn provided(id: &str, run: u64, running: Running) -> Self {
        let (raw, exec, tool) = match running {
            Running::Simlock(lease) if lease.platform() == DevicePlatform::Android => (
                lease.address().to_owned(),
                Exec::Simlock(lease),
                TargetTool::Android {
                    adb: "adb".into(),
                    physical: false,
                },
            ),
            running => (
                split_id(id).1.to_owned(),
                Exec::Local,
                TargetTool::Provided(running),
            ),
        };
        Self {
            id: id.to_owned(),
            raw,
            reach: Reach {
                exec,
                tools: Toolchain::default(),
                home: None,
            },
            tool,
            lease: Some(run),
            avd: None,
        }
    }

    fn key(&self) -> &str {
        &self.id
    }

    async fn run(
        &self,
        program: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<command::ToolOutput, String> {
        self.reach.exec.run(program, args, timeout).await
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
    /// How often a device that is starting is looked for.
    pub boot_poll: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Self {
            interval: Duration::from_millis(1000 / u64::from(DEVICE_MAX_FPS)),
            boot_poll: Duration::from_millis(1500),
        }
    }
}

type DeviceListings = HashMap<(Option<String>, ListSource), Vec<DeviceSummary>>;

/// The daemon-wide device hub.
pub struct DeviceService {
    data_dir: PathBuf,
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
    last_good: Mutex<DeviceListings>,
    /// Each device's input queue, so inputs run one at a time, in the order
    /// they arrived, from every client and agent. The number tells a queue
    /// that went idle whether the entry is still its own.
    inputs: Mutex<HashMap<String, (u64, mpsc::Sender<InputJob>)>>,
    next_queue: AtomicU64,
    /// The device hosts, in the order they were added. Changed under
    /// `settings_write`.
    remotes: Mutex<Vec<Arc<Remote>>>,
    /// The device providers a person added.
    providers: Providers,
    /// The `serve-sim` servers rein started, by device id: how to run it,
    /// where it is and the Simulator's UDID.
    sim_servers: Mutex<HashMap<String, (Exec, PathBuf, String)>>,
    /// The Simulators rein's last rotate left in landscape. Nothing reports
    /// how one is turned.
    landscape: Mutex<HashSet<String>>,
    /// The devices each thread's agents have open, oldest first.
    /// Changed, and told to `panels`, under one lock.
    opened: Mutex<HashMap<ThreadId, Vec<Opened>>>,
    next_open: AtomicU64,
    /// When rein last turned a device of this computer or a device host off,
    /// by id: an open that saw it running before that is too late.
    turned_off: Mutex<HashMap<String, Instant>>,
    /// Held while a thread's command is written or removed.
    opening: tokio::sync::Mutex<()>,
    /// Each device an agent opened or closed, for every connection.
    panels: broadcast::Sender<PanelChange>,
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

fn not_found(id: &str) -> ProtoError {
    proto(
        ProtoErrorCode::NotFound,
        format!("No device \"{id}\" on this computer"),
        "List the devices again",
    )
}

fn no_host(id: &str) -> ProtoError {
    proto(
        ProtoErrorCode::NotFound,
        format!("No device host \"{id}\""),
        "Add it in Settings → Labs → Devices",
    )
}

fn host_failed(label: &str, error: &str) -> ProtoError {
    proto(
        ProtoErrorCode::Internal,
        format!("{label} could not be reached: {error}"),
        "Check that ssh reaches it from this computer without asking anything",
    )
}

fn not_saved(error: String) -> ProtoError {
    proto(
        ProtoErrorCode::Internal,
        format!("the device settings could not be saved: {error}"),
        "Check that rein can write its data folder, then try again",
    )
}

fn phone_stays_on() -> ProtoError {
    proto(
        ProtoErrorCode::Unsupported,
        "A phone can't be turned off from rein",
        "Unplug it or turn it off on the phone",
    )
}

/// How many threads besides `thread` have `id` open.
fn others_with(opened: &HashMap<ThreadId, Vec<Opened>>, thread: &ThreadId, id: &str) -> usize {
    opened
        .iter()
        .filter(|(other, devices)| *other != thread && devices.iter().any(|d| d.id == id))
        .count()
}

fn ended_meanwhile(id: &str) -> ProtoError {
    proto(
        ProtoErrorCode::Conflict,
        format!("\"{id}\" ended or was replaced meanwhile"),
        "Call device_list, then device_open",
    )
}

/// The answer to an input whose device is not the one it was sent to.
fn missed(id: &str) -> ProtoError {
    proto(
        ProtoErrorCode::Conflict,
        format!("\"{id}\" ended or was replaced before the input reached it"),
        "Look at the device again, then repeat it",
    )
}

/// Why a thread gets no command for an emulator that did not say which AVD it
/// runs.
const UNNAMED_EMULATOR: &str = "rein could not confirm which virtual device this emulator runs, and another one could take its place; call device_open again for the command";

/// Why a thread gets no command for a device another thread drives.
const COMMAND_IN_USE: &str = "another thread has this device's only agent-device session; once that thread closes the device, call device_open again for the command";

fn tool_failed(error: String) -> ProtoError {
    proto(
        ProtoErrorCode::Internal,
        error,
        "Check that the device is still connected, then try again",
    )
}

/// How long stopping the daemon waits for agents' device sessions to end.
const SESSIONS_END_WAIT: std::time::Duration = std::time::Duration::from_secs(3);

/// Ends the `agent-device` sessions of `gone`, side by side.
async fn end_all(gone: Vec<(ThreadId, Opened)>) {
    futures::future::join_all(gone.iter().filter_map(|(_, open)| {
        let launcher = open.launcher.as_ref()?;
        Some(launcher.end_session())
    }))
    .await;
}

impl DeviceService {
    /// Opens the hub with the settings in `data_dir`.
    pub fn new(data_dir: &Path, env: ToolEnv, timing: Timing) -> Arc<Self> {
        let settings_path = data_dir.join(SETTINGS_FILE);
        let file: SettingsFile = std::fs::read(&settings_path)
            .ok()
            .and_then(|bytes| serde_json::from_slice(&bytes).ok())
            .unwrap_or_default();
        // The file can be edited by hand: only an address that passes the
        // same check as a typed one reaches `ssh`.
        let remotes = file
            .hosts
            .into_iter()
            .filter(|host| {
                hosts::plausible_host_id(&host.id)
                    && hosts::check_target(&host.target).is_ok_and(|target| target == host.target)
            })
            .map(Remote::new)
            .collect();
        agent_cli::clear(data_dir);
        let providers = Providers::open(data_dir, file.switches.enabled);
        Self::with_providers(data_dir, env, timing, file.switches, remotes, providers)
    }

    fn with_providers(
        data_dir: &Path,
        env: ToolEnv,
        timing: Timing,
        switches: DeviceSettings,
        remotes: Vec<Arc<Remote>>,
        providers: Providers,
    ) -> Arc<Self> {
        let this = Arc::new(Self {
            data_dir: data_dir.to_owned(),
            settings_path: data_dir.join(SETTINGS_FILE),
            env,
            timing,
            settings: watch::Sender::new(switches),
            changes: broadcast::channel(8).0,
            revision: AtomicU64::new(0),
            settings_write: Mutex::new(()),
            streams: Mutex::new(HashMap::new()),
            screens: Mutex::new(HashMap::new()),
            known: Mutex::new(HashMap::new()),
            last_good: Mutex::new(HashMap::new()),
            inputs: Mutex::new(HashMap::new()),
            next_queue: AtomicU64::new(0),
            remotes: Mutex::new(remotes),
            providers,
            sim_servers: Mutex::new(HashMap::new()),
            landscape: Mutex::new(HashSet::new()),
            opened: Mutex::new(HashMap::new()),
            next_open: AtomicU64::new(0),
            turned_off: Mutex::new(HashMap::new()),
            opening: tokio::sync::Mutex::new(()),
            panels: broadcast::channel(32).0,
        });
        this.providers.attach(&this);
        this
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
        self.write_settings(next, &self.hosts())?;
        let revision = self.revision.fetch_add(1, Ordering::SeqCst) + 1;
        self.settings.send_replace(next);
        let _ = self.changes.send((next, revision));
        if !next.enabled {
            self.hang_up();
        }
        if !next.enabled || !next.agent_tools {
            // The commands agents were given go with their access, and so do
            // their sessions, which would keep other threads off the devices.
            let gone = self.drop_opened(|_| true);
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(end_all(gone));
            }
        }
        Ok((next, revision))
    }

    fn write_settings(
        &self,
        switches: DeviceSettings,
        hosts: &[DeviceHostConfig],
    ) -> Result<(), String> {
        let file = SettingsFile {
            switches,
            hosts: hosts.to_vec(),
        };
        let bytes = serde_json::to_vec_pretty(&file)
            .map_err(|error| format!("could not encode the device settings: {error}"))?;
        crate::rewind::write_atomic(&self.settings_path, &bytes)
    }

    /// Devices went off: the device hosts are let go, and the `serve-sim`
    /// servers rein started are stopped.
    fn hang_up(&self) {
        self.stop_sim_servers(|_| true);
        // Nobody could stop them from here any more, and some cost money.
        self.providers.stop_all();
        for remote in self.remotes() {
            remote.reset();
        }
    }

    /// Stops the `serve-sim` servers rein started for the devices `which`
    /// names. One that was already running when rein first used it is not
    /// rein's to stop.
    fn stop_sim_servers(&self, which: impl Fn(&str) -> bool) {
        let mut servers = self.sim_servers.lock().unwrap_or_else(|p| p.into_inner());
        let ids: Vec<String> = servers.keys().filter(|id| which(id)).cloned().collect();
        for id in ids {
            let Some((exec, serve_sim, udid)) = servers.remove(&id) else {
                continue;
            };
            if let Ok(runtime) = tokio::runtime::Handle::try_current() {
                runtime.spawn(async move {
                    let args = ios::stop_server(&udid);
                    if let Err(error) = exec.run(&serve_sim, &args, LIST_TIMEOUT).await {
                        tracing::debug!(%error, "a serve-sim server could not be stopped");
                    }
                });
            }
        }
    }

    fn remotes(&self) -> Vec<Arc<Remote>> {
        self.remotes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .clone()
    }

    fn remote(&self, id: &str) -> Option<Arc<Remote>> {
        self.remotes()
            .into_iter()
            .find(|remote| remote.config.id == id)
    }

    /// Whether `remote` is still saved, with the address it has here.
    fn is_current_remote(&self, remote: &Arc<Remote>) -> bool {
        self.remote(&remote.config.id)
            .is_some_and(|now| Arc::ptr_eq(&now, remote))
    }

    /// The device hosts, as they were saved.
    pub fn hosts(&self) -> Vec<DeviceHostConfig> {
        self.remotes()
            .iter()
            .map(|remote| remote.config.clone())
            .collect()
    }

    /// Adds a device host, or changes the one `id` names. Nothing connects
    /// until devices are listed.
    pub fn save_host(&self, id: Option<&str>, label: &str, target: &str) -> Result<(), ProtoError> {
        let invalid = |message: &str| {
            proto(
                ProtoErrorCode::InvalidRequest,
                message,
                "Change it, then save",
            )
        };
        let label = hosts::check_label(label).map_err(invalid)?;
        let target = hosts::check_target(target).map_err(invalid)?;
        let _write = self
            .settings_write
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut all = self.hosts();
        let config = match id {
            Some(id) => {
                let host = all
                    .iter_mut()
                    .find(|host| host.id == id)
                    .ok_or_else(|| no_host(id))?;
                host.label = label;
                host.target = target;
                host.clone()
            }
            None => {
                if all.len() >= DEVICE_HOSTS_MAX {
                    return Err(proto(
                        ProtoErrorCode::Conflict,
                        "This computer has as many device hosts as it can keep",
                        "Remove one, then add this one",
                    ));
                }
                let host = DeviceHostConfig {
                    id: hosts::new_id(&label, &all),
                    label,
                    target,
                };
                all.push(host.clone());
                host
            }
        };
        self.write_settings(self.settings(), &all)
            .map_err(not_saved)?;
        let id = config.id.clone();
        let remote = Remote::new(config);
        {
            let mut remotes = self.remotes.lock().unwrap_or_else(|p| p.into_inner());
            match remotes.iter_mut().find(|old| old.config.id == id) {
                Some(old) => *old = remote,
                None => remotes.push(remote),
            }
        }
        // After the change: what still comes in for the old address is
        // refused from here on.
        self.let_go(&id);
        Ok(())
    }

    /// Removes a device host. Its devices keep running.
    pub fn remove_host(&self, id: &str) -> Result<(), ProtoError> {
        let _write = self
            .settings_write
            .lock()
            .unwrap_or_else(|p| p.into_inner());
        let mut all = self.hosts();
        let before = all.len();
        all.retain(|host| host.id != id);
        if all.len() == before {
            return Err(no_host(id));
        }
        self.write_settings(self.settings(), &all)
            .map_err(not_saved)?;
        self.remotes
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|remote| remote.config.id != id);
        self.let_go(id);
        Ok(())
    }

    /// The device providers, for a person who may change them.
    pub fn provider_entries(&self) -> Vec<DeviceProviderEntry> {
        self.providers.entries()
    }

    /// Adds a device provider, or changes the one `id` names.
    pub fn save_provider(
        &self,
        id: Option<&str>,
        label: &str,
        setup: DeviceProviderSetup,
        token: Option<&str>,
    ) -> Result<(), ProtoError> {
        self.providers.save(id, label, setup, token)
    }

    /// Removes a device provider and gives its devices back.
    pub fn remove_provider(&self, id: &str) -> Result<(), ProtoError> {
        self.providers.remove(id)?;
        self.let_go(id);
        Ok(())
    }

    /// The device provider `host` names, if it is one.
    fn provider(&self, host: Option<&str>) -> Result<Option<Arc<Provider>>, ProtoError> {
        let Some(id) = host.filter(|id| providers::is_provider_id(id)) else {
            return Ok(None);
        };
        self.providers.get(id).map(Some).ok_or_else(|| no_host(id))
    }

    /// Lists a provider's devices as it last had them and remembers them.
    fn list_provider(&self, provider: &Provider) -> (DeviceHostView, providers::Listed) {
        let mut listed = provider.list();
        let view = provider.view(&listed);
        let mut known = self.known.lock().unwrap_or_else(|p| p.into_inner());
        known.retain(|id, _| split_id(id).0 != Some(view.id.as_str()));
        for device in &mut listed.devices {
            device.id = full_id(Some(&view.id), &device.id);
            device.host = Some(view.id.clone());
            known.insert(
                device.id.clone(),
                Known {
                    device: device.clone(),
                    unconfirmed: None,
                },
            );
        }
        drop(known);
        (view, listed)
    }

    /// Drops everything about the devices of device host `host`: it was
    /// removed, or its address may now be another computer's.
    fn let_go(&self, host: &str) {
        let on_host = |id: &str| split_id(id).0 == Some(host);
        self.stop_sim_servers(on_host);
        {
            let mut streams = self.streams.lock().unwrap_or_else(|p| p.into_inner());
            streams.retain(|id, stream| {
                if on_host(id) {
                    stream
                        .events
                        .send_replace(StreamEvent::Ended(DeviceStreamEnd::DeviceGone));
                }
                !on_host(id)
            });
        }
        self.known
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|id, _| !on_host(id));
        self.screens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|id, _| !on_host(id));
        self.last_good
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .retain(|(of, _), _| of.as_deref() != Some(host));
        self.drop_opened(|open| on_host(&open.id));
    }

    /// Takes the opens `which` names from their threads: their commands stop
    /// working, the Device tabs are told, and nothing counts them any more.
    fn drop_opened(&self, which: impl Fn(&Opened) -> bool) -> Vec<(ThreadId, Opened)> {
        let mut opened = self.opened.lock().unwrap_or_else(|p| p.into_inner());
        let mut gone = Vec::new();
        opened.retain(|thread, devices| {
            let (ended, kept): (Vec<_>, Vec<_>) =
                std::mem::take(devices).into_iter().partition(&which);
            *devices = kept;
            for open in ended {
                if let Some(launcher) = &open.launcher {
                    launcher.revoke();
                }
                let _ = self.panels.send(PanelChange {
                    thread: thread.clone(),
                    device: open.id.clone(),
                    open: false,
                });
                gone.push((thread.clone(), open));
            }
            !devices.is_empty()
        });
        gone
    }

    /// Ends the `agent-device` sessions of opens that went without
    /// [`Self::close`], so that they don't keep another thread off the
    /// device when it is back.
    fn end_sessions(self: &Arc<Self>, gone: Vec<(ThreadId, Opened)>) {
        if gone.iter().all(|(_, open)| open.launcher.is_none()) {
            return;
        }
        let service = Arc::clone(self);
        tokio::spawn(async move {
            for (thread, open) in gone {
                let Some(launcher) = &open.launcher else {
                    continue;
                };
                let _opening = service.opening.lock().await;
                // The thread has the same session again when it opened the
                // device again.
                if service.has_open(&thread, |now| now.id == open.id)
                    || service.require_allowed(InputOrigin::Agent).is_err()
                {
                    continue;
                }
                launcher.end_session().await;
            }
        });
    }

    /// Ends every agent's device session before the daemon stops, within
    /// [`SESSIONS_END_WAIT`]: the next daemon knows nothing of them.
    pub async fn shutdown(&self) {
        let gone = self.drop_opened(|_| true);
        if tokio::time::timeout(SESSIONS_END_WAIT, end_all(gone))
            .await
            .is_err()
        {
            tracing::warn!("some agents' device sessions did not end in time");
        }
    }

    fn has_open(&self, thread: &ThreadId, which: impl Fn(&Opened) -> bool) -> bool {
        self.opened
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(thread)
            .is_some_and(|devices| devices.iter().any(which))
    }

    /// A device provider's session or lease `run`, which `id` stood for, is
    /// over: nothing of it may pass to the next one with that id. Called by
    /// the provider under its own lock (see [`providers::Ended`]).
    fn run_ended(&self, id: &str, run: u64) {
        self.stopped(id);
        self.screens
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        let stream = self
            .streams
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned();
        if let Some(stream) = stream {
            let reason = if self.settings().enabled {
                DeviceStreamEnd::DeviceGone
            } else {
                DeviceStreamEnd::TurnedOff
            };
            self.end(id, &stream, reason);
        }
        self.drop_opened(|open| open.id == id && open.run == Some(run));
    }

    /// Each device an agent opens or closes from now on.
    pub fn subscribe_panels(&self) -> broadcast::Receiver<PanelChange> {
        self.panels.subscribe()
    }

    /// The devices agents have open.
    pub fn opened(&self) -> Vec<DeviceOpen> {
        self.opened
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .iter()
            .flat_map(|(thread, devices)| {
                devices.iter().map(|device| DeviceOpen {
                    thread_id: thread.clone(),
                    device_id: device.id.clone(),
                })
            })
            .collect()
    }

    /// Each later change of the switches, with its revision.
    pub fn subscribe(&self) -> broadcast::Receiver<(DeviceSettings, u64)> {
        self.changes.subscribe()
    }

    /// The switches `origin` needs, read now. Checked again after every
    /// wait (a listing, a tool) and before every command, so turning a
    /// switch off stops whatever had not run yet.
    fn require_allowed(&self, origin: InputOrigin) -> Result<(), ProtoError> {
        crate::server::check_effect()?;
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
        exec: &Exec,
        program: &Path,
        args: &[String],
        timeout: Duration,
    ) -> Result<command::ToolOutput, String> {
        if !self.settings().enabled {
            return Err("Devices was turned off".into());
        }
        exec.run(program, args, timeout).await
    }

    /// This computer and its tools.
    fn local_reach(&self) -> Reach {
        Reach {
            exec: Exec::Local,
            tools: Toolchain::detect(&self.env),
            home: None,
        }
    }

    /// Lists the tools and devices, here and on the device hosts. Runs
    /// nothing while Devices is off, and nothing more once it goes off
    /// part-way; such a listing is empty.
    ///
    /// The device hosts are asked beside this computer. A slow or dead one
    /// holds the listing up for [`REMOTE_WAIT`] at most and keeps the devices
    /// it listed last.
    pub async fn list(self: &Arc<Self>) -> Listing {
        self.list_waiting(REMOTE_WAIT).await
    }

    /// [`Self::list`], waiting up to `wait` for the device hosts.
    pub async fn list_waiting(self: &Arc<Self>, wait: Duration) -> Listing {
        if !self.settings().enabled {
            self.last_good
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .clear();
            return Listing::default();
        }
        let deadline = tokio::time::Instant::now() + wait;
        let scans: Vec<_> = self
            .remotes()
            .into_iter()
            .map(|remote| {
                let scan = self.scan_remote(&remote, false);
                (remote, scan)
            })
            .collect();
        let asks: Vec<_> = self
            .providers
            .all()
            .into_iter()
            .map(|provider| {
                let asked = Arc::clone(&provider);
                // Goes on past the deadline, for the next listing.
                (provider, tokio::spawn(async move { asked.refresh().await }))
            })
            .collect();
        let reach = self.local_reach();
        let (devices, problems) = self.scan(None, &reach).await;
        let mut listing = Listing {
            tools: reach.tools,
            devices,
            problems,
            hosts: Vec::new(),
        };
        for (remote, mut scan) in scans {
            let finished = scan.wait_for(|state| !state.scanning);
            let _ = tokio::time::timeout_at(deadline, finished).await.is_ok();
            let state = scan.borrow().clone();
            listing.hosts.push(remote.view(&state));
            listing.problems.extend(
                state
                    .problems
                    .iter()
                    .map(|problem| format!("{}: {problem}", remote.config.label)),
            );
            listing.devices.extend(state.devices);
        }
        for (provider, ask) in asks {
            let _ = tokio::time::timeout_at(deadline, ask).await;
            // Removed, or Devices went off, meanwhile.
            if !self.settings().enabled || self.providers.get(&provider.config().id).is_none() {
                continue;
            }
            let (view, listed) = self.list_provider(&provider);
            listing.problems.extend(
                listed
                    .problems
                    .iter()
                    .map(|problem| format!("{}: {problem}", view.label)),
            );
            listing.devices.extend(listed.devices);
            listing.hosts.push(view);
        }
        // This computer's first, then Android, then the running ones.
        listing.devices.sort_by(|a, b| {
            let rank = |d: &DeviceSummary| {
                (
                    d.host.clone(),
                    d.platform != DevicePlatform::Android,
                    d.state != DeviceState::Running,
                )
            };
            rank(a).cmp(&rank(b)).then_with(|| a.name.cmp(&b.name))
        });
        if !self.settings().enabled {
            return Listing::default();
        }
        listing
    }

    /// Starts a listing of one device host unless one is under way, and
    /// follows it. A host that just failed is left alone for a while, unless
    /// `now`.
    fn scan_remote(
        self: &Arc<Self>,
        remote: &Arc<Remote>,
        now: bool,
    ) -> watch::Receiver<RemoteState> {
        let follow = remote.state.subscribe();
        let start = remote.state.send_if_modified(|state| {
            let resting = !now
                && state.error.is_some()
                && state.tried.is_some_and(|at| at.elapsed() < REMOTE_RETRY);
            let start = !state.scanning && !resting;
            state.scanning |= start;
            start
        });
        if start {
            let service = Arc::clone(self);
            let remote = Arc::clone(remote);
            tokio::spawn(async move {
                let found = service.ask_remote(&remote).await;
                let current = service.is_current_remote(&remote);
                let enabled = service.settings().enabled;
                if let (Err(_), true) = (&found, current) {
                    // Its emulators' serials may be others' by now.
                    service.unconfirm(&remote.config.id);
                }
                remote.state.send_modify(|state| {
                    if !enabled {
                        *state = RemoteState::default();
                        return;
                    }
                    state.scanning = false;
                    state.tried = Some(Instant::now());
                    match found {
                        Ok((reach, devices, problems)) => {
                            state.reach = Some(reach);
                            state.devices = devices;
                            state.problems = problems;
                            state.error = None;
                        }
                        Err(error) => {
                            state.problems.clear();
                            state.error = Some(error);
                        }
                    }
                });
            });
        }
        follow
    }

    async fn ask_remote(
        self: &Arc<Self>,
        remote: &Arc<Remote>,
    ) -> Result<(Reach, Vec<DeviceSummary>, Vec<String>), String> {
        if !self.settings().enabled {
            return Err("Devices was turned off".into());
        }
        let ssh = {
            let mut ssh = remote.ssh.lock().unwrap_or_else(|p| p.into_inner());
            match &*ssh {
                Some(ssh) => Arc::clone(ssh),
                None => {
                    let program = self.env.ssh().ok_or("ssh is not installed here")?;
                    let made = SshHost::new(program, remote.config.target.clone());
                    *ssh = Some(Arc::clone(&made));
                    made
                }
            }
        };
        let reach = ssh.probe().await?;
        let (devices, problems) = self.scan(Some(remote), &reach).await;
        Ok((reach, devices, problems))
    }

    /// Lists the devices of one computer and remembers them. What agents have
    /// open there and is gone, or is another emulator by now, is taken from
    /// them. The listing is empty, and nothing is remembered, once Devices is
    /// off or the host is gone.
    async fn scan(
        self: &Arc<Self>,
        remote: Option<&Arc<Remote>>,
        reach: &Reach,
    ) -> (Vec<DeviceSummary>, Vec<String>) {
        let began = Instant::now();
        let (mut adb_answered, mut simctl_answered) = (false, false);
        let host = remote.map(|remote| remote.config.id.as_str());
        // Emulators listed from `adb`'s last good answer, by serial, with
        // the AVD each ran (see [`Known::unconfirmed`]).
        let mut unconfirmed: HashMap<String, Option<String>> = HashMap::new();
        let mut listing = Listing::default();
        if let Some(adb) = &reach.tools.adb {
            adb_answered = self
                .list_android(host, reach, adb, &mut listing, &mut unconfirmed)
                .await;
        } else {
            self.forget(host, ListSource::Adb);
            self.forget(host, ListSource::Avds);
        }
        if let Some(xcrun) = &reach.tools.xcrun {
            let args = ["simctl", "list", "-j", "devices"].map(str::to_owned);
            let listed = self
                .list_tool(&reach.exec, xcrun, &args, LIST_TIMEOUT)
                .await
                .and_then(|output| parse::simctl_devices(&output.text()));
            let (mut devices, answered) =
                self.settle(host, ListSource::Simctl, listed, &mut listing.problems);
            simctl_answered = answered;
            for device in &mut devices {
                device.accepts_input =
                    device.state == DeviceState::Running && reach.tools.serve_sim.is_some();
            }
            listing.devices.extend(devices);
        } else {
            self.forget(host, ListSource::Simctl);
        }
        // A host saved with another address meanwhile is another computer.
        let current = remote.is_none_or(|remote| self.is_current_remote(remote));
        if !self.settings().enabled || !current {
            return (Vec::new(), Vec::new());
        }
        let mut known = self.known.lock().unwrap_or_else(|p| p.into_inner());
        known.retain(|id, _| split_id(id).0 != host);
        for device in &mut listing.devices {
            let unconfirmed = unconfirmed.remove(&device.id);
            device.id = full_id(host, &device.id);
            device.host = host.map(str::to_owned);
            known.insert(
                device.id.clone(),
                Known {
                    device: device.clone(),
                    unconfirmed,
                },
            );
        }
        drop(known);
        let gone = self.drop_opened(|open| {
            split_id(&open.id).0 == host
                && open.at < began
                && !open.is_listed(&listing.devices, adb_answered, simctl_answered)
        });
        self.end_sessions(gone);
        (listing.devices, listing.problems)
    }

    /// A device host stopped answering: its emulators are asked who they are
    /// before anything reaches them again.
    fn unconfirm(&self, host: &str) {
        let mut known = self.known.lock().unwrap_or_else(|p| p.into_inner());
        for (id, known) in known.iter_mut() {
            if split_id(id).0 == Some(host) && known.device.kind == DeviceKind::Emulator {
                known.unconfirmed = Some(known.device.avd.clone());
            }
        }
    }

    /// Lists one computer's devices again and waits for the answer.
    async fn refresh(self: &Arc<Self>, host: Option<&str>) -> Result<(), ProtoError> {
        let Some(host) = host else {
            if self.settings().enabled {
                self.scan(None, &self.local_reach()).await;
            }
            return Ok(());
        };
        if let Some(provider) = self.provider(Some(host))? {
            provider.refresh().await;
            self.list_provider(&provider);
            return Ok(());
        }
        let remote = self.remote(host).ok_or_else(|| no_host(host))?;
        let mut scan = self.scan_remote(&remote, true);
        let finished = scan.wait_for(|state| !state.scanning);
        let answered = tokio::time::timeout(REMOTE_FULL_WAIT, finished)
            .await
            .is_ok();
        let error = if answered {
            scan.borrow().error.clone()
        } else {
            Some("it did not answer in time".to_owned())
        };
        match error {
            Some(error) => Err(host_failed(&remote.config.label, &error)),
            None => Ok(()),
        }
    }

    /// A computer and its tools. A device host that has not answered yet is
    /// asked.
    async fn reach(self: &Arc<Self>, host: Option<&str>) -> Result<Reach, ProtoError> {
        // A provider's device is driven from here.
        let Some(host) = host.filter(|host| !providers::is_provider_id(host)) else {
            return Ok(self.local_reach());
        };
        let known = |remote: &Remote| remote.state.borrow().reach.clone();
        let remote = self.remote(host).ok_or_else(|| no_host(host))?;
        if let Some(reach) = known(&remote) {
            return Ok(reach);
        }
        self.refresh(Some(host)).await?;
        known(&remote).ok_or_else(turned_off)
    }

    /// What the newest listing said about `id`.
    fn known(&self, id: &str) -> Option<Known> {
        self.known
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(id)
            .cloned()
    }

    /// What `source` lists this time: what it found, remembered as its last
    /// good answer, or after a failure its last good answer again, with the
    /// failure in `problems`. The flag says whether the tool answered.
    fn settle(
        &self,
        host: Option<&str>,
        source: ListSource,
        listed: Result<Vec<DeviceSummary>, String>,
        problems: &mut Vec<String>,
    ) -> (Vec<DeviceSummary>, bool) {
        let mut last_good = self.last_good.lock().unwrap_or_else(|p| p.into_inner());
        let source = (host.map(str::to_owned), source);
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
        let (host, raw) = split_id(id);
        self.known
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        self.sim_servers
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        self.landscape
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(id);
        let off = |device: &mut DeviceSummary| {
            device.state = DeviceState::Off;
            device.accepts_input = false;
        };
        {
            let mut last_good = self.last_good.lock().unwrap_or_else(|p| p.into_inner());
            let source = |source| (host.map(str::to_owned), source);
            if let Some(devices) = last_good.get_mut(&source(ListSource::Adb)) {
                devices.retain(|device| device.id != raw);
            }
            if let Some(devices) = last_good.get_mut(&source(ListSource::Simctl)) {
                devices
                    .iter_mut()
                    .filter(|device| device.id == raw)
                    .for_each(off);
            }
        }
        if let Some(remote) = host.and_then(|host| self.remote(host)) {
            remote.state.send_modify(|state| {
                state
                    .devices
                    .retain(|device| device.id != id || device.platform == DevicePlatform::Ios);
                state
                    .devices
                    .iter_mut()
                    .filter(|device| device.id == id)
                    .for_each(off);
            });
        }
    }

    /// Forgets what `source` listed: its tool is gone.
    fn forget(&self, host: Option<&str>, source: ListSource) {
        self.last_good
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .remove(&(host.map(str::to_owned), source));
    }

    /// Lists the Android devices of one computer, and says whether `adb`
    /// answered.
    async fn list_android(
        &self,
        host: Option<&str>,
        reach: &Reach,
        adb: &Path,
        listing: &mut Listing,
        unconfirmed: &mut HashMap<String, Option<String>>,
    ) -> bool {
        let listed = self.list_adb(&reach.exec, adb).await;
        let (devices, answered) = self.settle(host, ListSource::Adb, listed, &mut listing.problems);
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
        let Some(emulator) = &reach.tools.emulator else {
            self.forget(host, ListSource::Avds);
            return answered;
        };
        let listed = self
            .list_tool(
                &reach.exec,
                emulator,
                &["-list-avds".to_owned()],
                LIST_TIMEOUT,
            )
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
                        host: None,
                        lease: None,
                    })
                    .collect()
            });
        let (avds, _) = self.settle(host, ListSource::Avds, listed, &mut listing.problems);
        listing.devices.extend(avds.into_iter().filter(|avd| {
            avd.avd
                .as_ref()
                .is_none_or(|name| !running_avds.contains(name))
        }));
        answered
    }

    /// The devices `adb` reaches, each running one asked for its details.
    async fn list_adb(&self, exec: &Exec, adb: &Path) -> Result<Vec<DeviceSummary>, String> {
        let args = ["devices", "-l"].map(str::to_owned);
        let output = self.list_tool(exec, adb, &args, LIST_TIMEOUT).await?;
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
                host: None,
                lease: None,
            };
            if device.state == DeviceState::Running {
                let props = self
                    .list_tool(
                        exec,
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
                        .list_tool(exec, adb, &args, QUERY_TIMEOUT)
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
    async fn target(self: &Arc<Self>, id: &str, origin: InputOrigin) -> Result<Target, ProtoError> {
        self.require_allowed(origin)?;
        let (host, raw) = split_id(id);
        if !parse::plausible_id(raw) {
            return Err(not_found(id));
        }
        let known = match self.known(id) {
            Some(known) if known.device.state == DeviceState::Running => known,
            _ => {
                self.refresh(host).await?;
                self.known(id).ok_or_else(|| not_found(id))?
            }
        };
        let Known {
            device,
            unconfirmed,
        } = known;
        // A listing can take seconds: a switch may have gone off since.
        self.require_allowed(origin)?;
        if device.state != DeviceState::Running {
            return Err(proto(
                ProtoErrorCode::Conflict,
                "The device is not running",
                "Start it, then try again",
            ));
        }
        if let Some(provider) = self.provider(host)? {
            let (run, running) = provider.running(raw).ok_or_else(|| not_found(id))?;
            return Ok(Target::provided(id, run, running));
        }
        let reach = self.reach(host).await?;
        let tool = match device.platform {
            DevicePlatform::Android => {
                let adb = reach
                    .tools
                    .adb
                    .clone()
                    .ok_or_else(|| tool_failed("adb is no longer installed".into()))?;
                if let Some(expected) = unconfirmed {
                    self.confirm_emulator(&reach.exec, &adb, raw, expected.as_deref())
                        .await?;
                    self.require_allowed(origin)?;
                }
                TargetTool::Android {
                    adb,
                    physical: device.kind == DeviceKind::Physical,
                }
            }
            DevicePlatform::Ios => TargetTool::Ios {
                xcrun: reach
                    .tools
                    .xcrun
                    .clone()
                    .ok_or_else(|| tool_failed("xcrun is no longer installed".into()))?,
            },
        };
        Ok(Target {
            id: id.to_owned(),
            raw: raw.to_owned(),
            reach,
            tool,
            lease: None,
            avd: device.avd,
        })
    }

    /// Asks emulator `serial` which AVD it runs, and refuses unless it is
    /// `expected`: another emulator may have taken the serial since (see
    /// [`Known::unconfirmed`]). One whose AVD nobody knew is never confirmed.
    async fn confirm_emulator(
        &self,
        exec: &Exec,
        adb: &Path,
        serial: &str,
        expected: Option<&str>,
    ) -> Result<(), ProtoError> {
        let args = ["-s", serial, "emu", "avd", "name"].map(str::to_owned);
        let running = exec
            .run(adb, &args, QUERY_TIMEOUT)
            .await
            .ok()
            .and_then(|output| parse::emu_avd_name(&output.text()));
        match (expected, running) {
            (Some(expected), Some(running)) if expected == running => Ok(()),
            _ => Err(proto(
                ProtoErrorCode::Conflict,
                "rein can't confirm which emulator this is",
                "List the devices again",
            )),
        }
    }

    /// Starts an AVD (`avd:<name>`), boots a Simulator, or asks a device
    /// provider for a device that costs nothing.
    pub async fn start(self: &Arc<Self>, id: &str, origin: InputOrigin) -> Result<(), ProtoError> {
        self.start_approved(id, origin, None).await
    }

    /// [`Self::start`], also for a device that costs money when a person
    /// agreed to pay for `approved` minutes of it.
    pub async fn start_approved(
        self: &Arc<Self>,
        id: &str,
        origin: InputOrigin,
        approved: Option<u32>,
    ) -> Result<(), ProtoError> {
        self.require_allowed(origin)?;
        let (host, raw) = split_id(id);
        if let Some(provider) = self.provider(host)? {
            let version = match self.local_reach().tools.agent_device {
                Some(program) => agent_cli::version(&program).await,
                None => None,
            };
            self.require_allowed(origin)?;
            let started = provider.start(raw, origin, approved, version).await;
            if !self.settings().enabled {
                // Devices went off while it was asked for.
                self.providers.stop_all();
            }
            return started;
        }
        if let Some(name) = raw.strip_prefix("avd:") {
            let reach = self.reach(host).await?;
            return self.start_avd(name, &reach, origin).await;
        }
        self.refresh(host).await?;
        self.require_allowed(origin)?;
        let device = self
            .known(id)
            .map(|known| known.device)
            .filter(|device| device.platform == DevicePlatform::Ios)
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
        let reach = self.reach(host).await?;
        let xcrun = reach
            .tools
            .xcrun
            .clone()
            .ok_or_else(|| tool_failed("xcrun is no longer installed".into()))?;
        let args = vec!["simctl".into(), "boot".into(), raw.to_owned()];
        self.require_allowed(origin)?;
        reach
            .exec
            .run(&xcrun, &args, BOOT_TIMEOUT)
            .await
            .map(|_| ())
            .map_err(tool_failed)
    }

    /// [`Self::start`], then waits until the device has booted. Answers the
    /// running device: an AVD (`avd:<name>`) runs under an id of its own
    /// (`emulator-5554`). One that already runs is answered at once.
    pub async fn start_and_wait(
        self: &Arc<Self>,
        id: &str,
        origin: InputOrigin,
    ) -> Result<DeviceSummary, ProtoError> {
        let (host, raw) = split_id(id);
        let avd = raw.strip_prefix("avd:");
        let until = Instant::now() + BOOTED_TIMEOUT;
        let mut started = false;
        loop {
            self.require_allowed(origin)?;
            self.refresh(host).await?;
            let device = self.current(id, avd);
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

    async fn start_avd(
        &self,
        name: &str,
        reach: &Reach,
        origin: InputOrigin,
    ) -> Result<(), ProtoError> {
        let emulator = reach.tools.emulator.clone().ok_or_else(|| {
            proto(
                ProtoErrorCode::Unsupported,
                "The Android Emulator is not installed on this computer",
                "Install it from Android Studio's SDK Manager",
            )
        })?;
        // Only a name the emulator itself lists, so nothing else reaches
        // its command line.
        self.require_allowed(origin)?;
        let avds = reach
            .exec
            .run(&emulator, &["-list-avds".to_owned()], LIST_TIMEOUT)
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
        // An SSH session has no screen to open a window on.
        if reach.exec.is_remote() || !self.env.has_display {
            args.push("-no-window".to_owned());
        }
        // Listing the AVDs took a while: the switch may have gone off.
        self.require_allowed(origin)?;
        if !reach.exec.is_remote() {
            return spawn_detached(&emulator, &args).map_err(tool_failed);
        }
        // The emulator outlives the SSH session that starts it.
        let mut detached = vec![
            "-c".to_owned(),
            r#"nohup "$@" >/dev/null 2>&1 </dev/null &"#.to_owned(),
            "sh".to_owned(),
            emulator.to_string_lossy().into_owned(),
        ];
        detached.extend(args);
        reach
            .exec
            .run(Path::new("sh"), &detached, LIST_TIMEOUT)
            .await
            .map(|_| ())
            .map_err(tool_failed)
    }

    /// Stops a running emulator or Simulator, also one that agents have
    /// open: it is taken from them.
    pub async fn stop(self: &Arc<Self>, id: &str, origin: InputOrigin) -> Result<(), ProtoError> {
        self.stop_owned(id, origin, None).await
    }

    /// [`Self::stop`]; with `owner`, only what that thread opened.
    async fn stop_owned(
        self: &Arc<Self>,
        id: &str,
        origin: InputOrigin,
        owner: Option<&Owner>,
    ) -> Result<(), ProtoError> {
        let (host, own) = split_id(id);
        if let Some(provider) = self.provider(host)? {
            self.require_allowed(origin)?;
            // Also one that is still starting: it may be billed already.
            // What rein keeps about it goes as its stop begins
            // ([`Self::run_ended`]): afterwards the id may be the next one's.
            return provider.stop(own, owner.and_then(|owner| owner.run)).await;
        }
        let target = self.target(id, origin).await?;
        let raw = target.raw.as_str();
        let (program, args) = match &target.tool {
            TargetTool::Android { adb, .. } => {
                if !raw.starts_with("emulator-") {
                    return Err(phone_stays_on());
                }
                (adb, ["-s", raw, "emu", "kill"].map(str::to_owned).to_vec())
            }
            TargetTool::Ios { xcrun } => (
                xcrun,
                ["simctl", "shutdown", raw].map(str::to_owned).to_vec(),
            ),
            TargetTool::Provided(_) => return Err(not_found(id)),
        };
        if let (TargetTool::Android { adb, .. }, Some(owner)) = (&target.tool, owner) {
            // Refused when the AVD was not known as it was opened.
            self.confirm_emulator(&target.reach.exec, adb, raw, owner.avd.as_deref())
                .await?;
        }
        self.require_allowed(origin)?;
        target
            .run(program, &args, LIST_TIMEOUT)
            .await
            .map_err(tool_failed)?;
        self.stopped(id);
        self.turned_off
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .insert(id.to_owned(), Instant::now());
        let gone = self.drop_opened(|open| open.id == id);
        if owner.is_none() {
            // An owner ended its session itself.
            self.end_sessions(gone);
        }
        Ok(())
    }

    /// The device `id` names now: itself, or the emulator its AVD runs as.
    fn current(&self, id: &str, avd: Option<&str>) -> Option<DeviceSummary> {
        let host = split_id(id).0;
        let known = self.known.lock().unwrap_or_else(|p| p.into_inner());
        let same_avd = |device: &&DeviceSummary| {
            avd.is_some() && device.avd.as_deref() == avd && device.host.as_deref() == host
        };
        // An emulator is its AVD, not its serial.
        known
            .values()
            .map(|known| &known.device)
            .filter(same_avd)
            .max_by_key(|device| (device.state == DeviceState::Running, device.id == id))
            .or_else(|| {
                known
                    .get(id)
                    .map(|known| &known.device)
                    .filter(|device| avd.is_none() || device.avd.is_none())
            })
            .cloned()
    }

    /// Opens a device for `thread`'s agent: starts it when it is off, waits
    /// for it up to `wait`, shows it in the thread's Device tab and writes
    /// the agent's command for it.
    pub async fn open(
        self: &Arc<Self>,
        thread: &ThreadId,
        id: &str,
        wait: Duration,
    ) -> Result<OpenOutcome, ProtoError> {
        let origin = InputOrigin::Agent;
        let deadline = Instant::now() + wait;
        self.require_allowed(origin)?;
        let (host, raw) = split_id(id);
        let provider = self.provider(host)?;
        let remote = host.and_then(|host| self.remote(host));
        let mut avd = raw.strip_prefix("avd:").map(str::to_owned);
        let mut started = false;
        let (device, seen) = loop {
            let seen = Instant::now();
            self.refresh(host).await?;
            self.require_allowed(origin)?;
            let device = self
                .current(id, avd.as_deref())
                .ok_or_else(|| not_found(id))?;
            // From here on it is this AVD, whichever serial it gets.
            avd = avd.or_else(|| device.avd.clone());
            match device.state {
                DeviceState::Running => break (device, seen),
                DeviceState::Off if !started => {
                    self.start(&device.id, origin).await?;
                    started = true;
                }
                // It was starting and is not any more.
                DeviceState::Off if provider.is_some() => {
                    let why = provider.as_ref().and_then(|provider| provider.failure(raw));
                    return Err(tool_failed(
                        why.unwrap_or_else(|| "the device was given back".into()),
                    ));
                }
                DeviceState::Off | DeviceState::Booting => {}
                DeviceState::Unauthorized => {
                    return Err(proto(
                        ProtoErrorCode::Conflict,
                        "The phone has not allowed USB debugging from its computer",
                        "Ask the person to allow it on the phone",
                    ));
                }
                DeviceState::Offline => {
                    return Err(proto(
                        ProtoErrorCode::Conflict,
                        "adb can see this device but can't talk to it",
                        "Ask the person to reconnect it",
                    ));
                }
            }
            if Instant::now() + self.timing.boot_poll > deadline {
                return Ok(OpenOutcome::Starting);
            }
            tokio::time::sleep(self.timing.boot_poll).await;
        };
        let reach = self.reach(host).await?;
        // The thread gets this run of the device or none: it can end, and the
        // id be the next one's, at any moment from here on.
        let running = match &provider {
            Some(provider) => Some(
                provider
                    .running(raw)
                    .ok_or_else(|| ended_meanwhile(&device.id))?,
            ),
            None => None,
        };
        let run = running.as_ref().map(|(run, _)| *run);
        // Before the lock: a pool's first one can take minutes.
        let daemon = match running {
            Some((_, running)) => self.daemon(running, &reach).await,
            None => Ok(None),
        };
        let avd = device
            .avd
            .clone()
            .filter(|_| device.kind == DeviceKind::Emulator);
        let _opening = self.opening.lock().await;
        self.require_allowed(origin)?;
        if let (None, Some(avd), Some(adb)) = (run, &avd, &reach.tools.adb) {
            // The listing can be an older one, when `adb` failed just now.
            self.confirm_emulator(&reach.exec, adb, split_id(&device.id).1, Some(avd.as_str()))
                .await?;
            self.require_allowed(origin)?;
        }
        let (kept, taken) = {
            let opened = self.opened.lock().unwrap_or_else(|p| p.into_inner());
            // Opening it again leaves the thread's command, and a call it is
            // running, alone.
            let kept = opened
                .get(thread)
                .and_then(|devices| devices.iter().find(|open| open.id == device.id))
                .filter(|open| open.run == run && open.avd == avd)
                .and_then(|open| open.launcher.clone())
                .filter(|launcher| launcher.serves(&reach));
            let taken = opened.iter().any(|(other, devices)| {
                other != thread
                    && devices.iter().any(|open| {
                        open.id == device.id
                            && open.launcher.as_ref().is_some_and(|l| l.exclusive())
                    })
            });
            (kept, taken)
        };
        let written = match (daemon, std::env::current_exe()) {
            _ if kept.is_some() => Ok(None),
            (Err(problem), _) => Err(problem),
            (Ok(Some(daemon)), _) if taken && daemon.session.is_some() => {
                Err(COMMAND_IN_USE.to_owned())
            }
            (Ok(daemon), Ok(reind)) => {
                Launcher::write(
                    &self.data_dir,
                    &self.settings_path,
                    &reind,
                    &reach,
                    Bind {
                        thread,
                        device: &device.id,
                        raw: split_id(&device.id).1,
                        ios: device.platform == DevicePlatform::Ios,
                        avd: avd.as_deref(),
                        daemon,
                    },
                )
                .await
            }
            (_, Err(error)) => Err(format!("rein could not find its own program: {error}")),
        };
        let (launcher, problem) = match written {
            Ok(Some(launcher)) => (Some(Arc::new(launcher)), None),
            Ok(None) if kept.is_some() => (kept, None),
            Ok(None) => (
                None,
                Some(
                    "agent-device is not installed on the device's computer (npm install -g agent-device)"
                        .to_owned(),
                ),
            ),
            Err(error) => (None, Some(error)),
        };
        let command = launcher.as_ref().map(|launcher| launcher.command.clone());
        let number = self.next_open.fetch_add(1, Ordering::Relaxed);
        let shared_with = {
            // A switch or the host that went off since, and a device that was
            // stopped, clear `opened` under this lock, so what is added here
            // is allowed.
            let mut opened = self.opened.lock().unwrap_or_else(|p| p.into_inner());
            self.require_allowed(origin)?;
            if let Some(host) = host
                && !remote.is_some_and(|remote| self.is_current_remote(&remote))
                && self.providers.get(host).is_none()
            {
                return Err(no_host(host));
            }
            let stopped = self
                .turned_off
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .get(&device.id)
                .is_some_and(|at| *at > seen);
            let revoked = command.as_ref().is_some_and(|command| !command.exists());
            if stopped || revoked {
                return Err(ended_meanwhile(&device.id));
            }
            let devices = opened.entry(thread.clone()).or_default();
            devices.retain(|open| open.id != device.id);
            devices.push(Opened {
                number,
                id: device.id.clone(),
                run,
                platform: device.platform,
                kind: device.kind,
                avd,
                at: Instant::now(),
                launcher,
            });
            let _ = self.panels.send(PanelChange {
                thread: thread.clone(),
                device: device.id.clone(),
                open: true,
            });
            others_with(&opened, thread, &device.id)
        };
        // Asked once it is in `opened`, and without that lock: a run that
        // ends from here on takes it out itself ([`Self::run_ended`]), and one
        // that ended before is noticed here.
        if let (Some(provider), Some(run)) = (&provider, run)
            && !provider.runs(raw, run)
        {
            self.drop_opened(|open| open.number == number);
            return Err(ended_meanwhile(&device.id));
        }
        Ok(OpenOutcome::Open {
            device: Box::new(device),
            command,
            problem,
            shared_with,
        })
    }

    /// How the thread's command reaches a provider's device; `None` without
    /// `agent-device` here.
    async fn daemon(
        &self,
        running: Running,
        reach: &Reach,
    ) -> Result<Option<providers::RemoteDaemon>, String> {
        let Some(program) = reach.tools.agent_device.clone() else {
            return Ok(None);
        };
        match running {
            Running::Eas(session) => session
                .daemon()
                .map(Some)
                .ok_or_else(|| "Expo gave the session no agent-device".to_owned()),
            Running::Simlock(lease) => {
                let dir = agent_cli::leased_dir(&self.data_dir);
                // Its own task, so the next call finds what this one began.
                let link = tokio::spawn(async move { lease.link(program, dir).await });
                match tokio::time::timeout(LINK_WAIT, link).await {
                    Ok(Ok(link)) => link.map(Some),
                    Ok(Err(error)) => Err(error.to_string()),
                    Err(_) => Err(
                        "agent-device is still connecting to the pool; call device_open again in a minute"
                            .into(),
                    ),
                }
            }
        }
    }

    /// Takes a device `thread`'s agent opened off the thread's Device tab,
    /// the newest one when `id` names none, and turns it off when `shutdown`.
    /// Returns its id. A device another thread has open stays on. One that
    /// cannot be turned off stays open, except a provider's: rein goes on
    /// ending that one, so nobody can use it any more. What ended since the
    /// thread opened it is not the thread's, whatever has its id now.
    pub async fn close(
        self: &Arc<Self>,
        thread: &ThreadId,
        id: Option<&str>,
        shutdown: bool,
    ) -> Result<String, ProtoError> {
        let origin = InputOrigin::Agent;
        self.require_allowed(origin)?;
        let _opening = self.opening.lock().await;
        let (number, id, launcher, kind, owner, others) = {
            let opened = self.opened.lock().unwrap_or_else(|p| p.into_inner());
            let device = opened
                .get(thread)
                .and_then(|devices| {
                    devices
                        .iter()
                        .rfind(|device| id.is_none_or(|id| device.id == id))
                })
                .ok_or_else(|| {
                    proto(
                        ProtoErrorCode::NotFound,
                        match id {
                            Some(id) => format!("\"{id}\" is not open in this thread"),
                            None => "No device is open in this thread".to_owned(),
                        },
                        "Only a device this thread opened with device_open can be closed",
                    )
                })?;
            (
                device.number,
                device.id.clone(),
                device.launcher.clone(),
                device.kind,
                Owner {
                    run: device.run,
                    avd: device.avd.clone(),
                },
                others_with(&opened, thread, &device.id),
            )
        };
        // Everything below waits, and the device can end or be replaced
        // meanwhile. Nobody can open it: that needs `opening`.
        let still_open = || {
            if self.has_open(thread, |open| open.number == number) {
                Ok(())
            } else {
                Err(ended_meanwhile(&id))
            }
        };
        if shutdown {
            if others > 0 {
                return Err(proto(
                    ProtoErrorCode::Conflict,
                    "Another thread has this device open, so it stays on",
                    "Close it without shutdown",
                ));
            }
            if kind == DeviceKind::Physical {
                return Err(phone_stays_on());
            }
            if owner.run.is_none() && kind == DeviceKind::Emulator && owner.avd.is_none() {
                return Err(proto(
                    ProtoErrorCode::Conflict,
                    "rein could not confirm which virtual device this emulator ran when it was opened, so it stays on",
                    "Close it without shutdown; a person can stop it in the Device tab",
                ));
            }
            if owner.run.is_none() {
                // Nobody says when one of these ends: a new listing does.
                self.refresh(split_id(&id).0).await?;
                still_open()?;
            }
        }
        if let Some(launcher) = &launcher {
            launcher.end_session().await;
        }
        if shutdown {
            still_open()?;
            self.stop_owned(&id, origin, Some(&owner)).await?;
        }
        self.drop_opened(|open| open.number == number);
        if !shutdown && launcher.is_some_and(|launcher| launcher.exclusive()) {
            // The next thread gets the same session: a call this one's
            // command was running is over first.
            tokio::time::sleep(agent_cli::LINGER).await;
        }
        Ok(id)
    }

    /// Queues one input for a running device and answers once it
    /// ran. The input joins the device's queue when this is called, not when
    /// the future is first polled, so callers that call in order are served
    /// in order: one input at a time per device, for every client and agent.
    pub fn input(
        self: &Arc<Self>,
        id: &str,
        input: DeviceInput,
        origin: InputOrigin,
    ) -> impl Future<Output = Result<(), ProtoError>> + Send + 'static {
        let aim = self.aim(id, origin);
        self.input_at(id, aim, input, origin)
    }

    /// What `id` stands for now, for the inputs meant for it. Refused where
    /// `origin` may not send any, and while a provider's device does not run.
    pub(crate) fn aim(&self, id: &str, origin: InputOrigin) -> Result<Aim, ProtoError> {
        self.require_allowed(origin)?;
        let (host, raw) = split_id(id);
        if !parse::plausible_id(raw) {
            return Err(not_found(id));
        }
        if let Some(provider) = self.provider(host)? {
            let (run, _) = provider.running(raw).ok_or_else(providers::not_running)?;
            return Ok(Aim {
                run: Some(run),
                remote: None,
                avd: None,
            });
        }
        let remote = host
            .map(|host| self.remote(host).ok_or_else(|| no_host(host)))
            .transpose()?;
        Ok(Aim {
            run: None,
            remote,
            avd: self.known(id).and_then(|known| known.device.avd),
        })
    }

    /// [`Self::input`], for the device `aim` was taken of and no later one.
    pub(crate) fn input_at(
        self: &Arc<Self>,
        id: &str,
        aim: Result<Aim, ProtoError>,
        input: DeviceInput,
        origin: InputOrigin,
    ) -> impl Future<Output = Result<(), ProtoError>> + Send + 'static {
        let (done, answer) = oneshot::channel();
        let queued = aim.and_then(|aim| {
            let job = InputJob {
                permission: crate::server::current_permission(),
                input,
                origin,
                aim,
                done,
            };
            self.enqueue_input(id, job)
        });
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
        self.require_allowed(job.origin)?;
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
                Ok(Some(job)) => {
                    let result = crate::server::checked_task(
                        job.permission,
                        self.run_input(&id, &job.input, job.origin, &job.aim),
                    )
                    .await;
                    let _ = job.done.send(result);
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

    /// Sends one input to what `aim` was taken of, checking the switches
    /// before every command.
    async fn run_input(
        self: &Arc<Self>,
        id: &str,
        input: &DeviceInput,
        origin: InputOrigin,
        aim: &Aim,
    ) -> Result<(), ProtoError> {
        let same_host = || {
            aim.remote
                .as_ref()
                .is_none_or(|remote| self.is_current_remote(remote))
        };
        if !same_host() {
            return Err(missed(id));
        }
        let target = self.target(id, origin).await?;
        // `target` is one run's from here on: a provider's session or lease
        // that ends now takes nothing, and the next one is never looked up.
        if !aim.is_at(&target) || !same_host() {
            return Err(missed(id));
        }
        let result = match &target.tool {
            TargetTool::Android { adb, physical } => {
                self.run_android_input(&target, adb, *physical, input, origin)
                    .await
            }
            TargetTool::Ios { .. } => self.run_ios_input(&target, input, origin).await,
            TargetTool::Provided(running) => {
                self.require_allowed(origin)?;
                running.input(input).await
            }
        };
        if let Some(stream) = self
            .streams
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(target.key())
        {
            stream.wake.notify_one();
        }
        result
    }

    /// Sends one input to a Simulator through `serve-sim`, whose server for
    /// it is started when none runs.
    async fn run_ios_input(
        &self,
        target: &Target,
        input: &DeviceInput,
        origin: InputOrigin,
    ) -> Result<(), ProtoError> {
        let serve_sim = target.reach.tools.serve_sim.as_ref().ok_or_else(|| {
            proto(
                ProtoErrorCode::Unsupported,
                "Input to an iOS Simulator needs serve-sim on its Mac",
                "Run npm install -g serve-sim there, then try again",
            )
        })?;
        let rotate = matches!(input, DeviceInput::Rotate);
        let landscape = !self
            .landscape
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .contains(target.key());
        let args = ios::input(&target.raw, input, landscape).map_err(input_error)?;
        self.require_allowed(origin)?;
        let mut sent = target.run(serve_sim, &args, IOS_INPUT_TIMEOUT).await;
        if sent
            .as_ref()
            .is_err_and(|error| error.contains(ios::NO_SERVER))
        {
            self.require_allowed(origin)?;
            target
                .run(
                    serve_sim,
                    &ios::start_server(&target.raw),
                    IOS_SERVER_TIMEOUT,
                )
                .await
                .map_err(tool_failed)?;
            self.sim_servers
                .lock()
                .unwrap_or_else(|p| p.into_inner())
                .insert(
                    target.key().to_owned(),
                    (
                        target.reach.exec.clone(),
                        serve_sim.clone(),
                        target.raw.clone(),
                    ),
                );
            if let Err(error) = self.require_allowed(origin) {
                if !self.settings().enabled {
                    // Devices went off while it started.
                    self.stop_sim_servers(|id| id == target.key());
                }
                return Err(error);
            }
            sent = target.run(serve_sim, &args, IOS_INPUT_TIMEOUT).await;
        }
        sent.map_err(tool_failed)?;
        if rotate {
            let mut turned = self.landscape.lock().unwrap_or_else(|p| p.into_inner());
            if landscape {
                turned.insert(target.key().to_owned());
            } else {
                turned.remove(target.key());
            }
        }
        Ok(())
    }

    /// Sends one input to an Android device, checking the switches before
    /// every command.
    async fn run_android_input(
        &self,
        target: &Target,
        adb: &Path,
        physical: bool,
        input: &DeviceInput,
        origin: InputOrigin,
    ) -> Result<(), ProtoError> {
        let serial = target.raw.as_str();
        let calls = if matches!(input, DeviceInput::Rotate) {
            // Rotating turns auto-rotate off, which a person's own phone
            // would keep long after rein; an emulator is rein's to turn.
            if physical {
                return Err(proto(
                    ProtoErrorCode::Unsupported,
                    "rein rotates emulators only",
                    "Turn the phone itself to rotate it",
                ));
            }
            self.require_allowed(origin)?;
            let current = target
                .run(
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
            let (width, height) = match self.screen(target.key()) {
                Some(size) => size,
                None => {
                    let allowed = || self.require_allowed(origin).map_err(|e| e.message);
                    let still = capture(target, &mut false, &allowed)
                        .await
                        .map_err(tool_failed)?;
                    self.remember_screen(target.key(), &still);
                    (still.screen_width, still.screen_height)
                }
            };
            command::android_input(input, width, height).map_err(input_error)?
        };
        for words in calls {
            // A switch turned off part-way stops the rest of this input.
            self.require_allowed(origin)?;
            let words: Vec<&str> = words.iter().map(String::as_str).collect();
            target
                .run(adb, &command::adb_shell(serial, &words), INPUT_TIMEOUT)
                .await
                .map_err(tool_failed)?;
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

    /// Takes one still now, for an agent's screenshot. A still taken while
    /// agent access went off is withheld.
    pub async fn screenshot(self: &Arc<Self>, id: &str) -> Result<Still, ProtoError> {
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

    /// Whether `stream` still is `key`'s loop: a device host that was removed
    /// or changed ended it.
    fn is_current(&self, key: &str, stream: &Arc<Stream>) -> bool {
        self.streams
            .lock()
            .unwrap_or_else(|p| p.into_inner())
            .get(key)
            .is_some_and(|current| Arc::ptr_eq(current, stream))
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
        // An input landed since the still before last.
        let mut touched = false;
        loop {
            if self.retire_if_unwatched(&key, &stream) {
                return;
            }
            if !settings.borrow_and_update().enabled {
                self.end(&key, &stream, DeviceStreamEnd::TurnedOff);
                return;
            }
            if !self.is_current(&key, &stream) {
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
            if !self.is_current(&key, &stream) {
                return;
            }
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
            let quiet = target.idle_interval(self.timing.interval);
            let idle = if std::mem::take(&mut touched) {
                // What the input set off may still have been moving.
                started + quiet.min(TOUCHED_AGAIN.max(self.timing.interval))
            } else {
                started + quiet
            };
            tokio::select! {
                () = tokio::time::sleep_until(idle.into()) => {}
                () = stream.wake.notified() => {
                    touched = true;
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
            "rein can only type plain ASCII text on a device",
            "Paste other text on the device instead",
        ),
        InputError::TooLong => (
            "The text is too long",
            "Send at most 1,000 characters at a time",
        ),
        InputError::Rotate => ("Rotate could not be sent", "Try again"),
        InputError::Key => (
            "A Simulator can't be sent this key from rein",
            "Use Home, Enter, text, taps and swipes",
        ),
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
    let raw_id = target.raw.as_str();
    let image = match &target.tool {
        TargetTool::Provided(running) => {
            allowed()?;
            running.still().await?
        }
        TargetTool::Android { adb, .. } => {
            // A pool's screenshot crosses the network as text: a PNG is a
            // tenth of the raw one.
            let raw = if *png_only || matches!(target.reach.exec, Exec::Simlock(_)) {
                None
            } else {
                allowed()?;
                let args = ["-s", raw_id, "exec-out", "screencap"].map(str::to_owned);
                let raw = target.run(adb, &args, CAPTURE_TIMEOUT).await?.stdout;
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
                    let args = ["-s", raw_id, "exec-out", "screencap", "-p"].map(str::to_owned);
                    let png = target.run(adb, &args, CAPTURE_TIMEOUT).await?.stdout;
                    tokio::task::spawn_blocking(move || image::load_from_memory(&png))
                        .await
                        .map_err(|error| error.to_string())?
                        .map_err(|error| format!("the screenshot could not be read: {error}"))?
                }
            }
        }
        TargetTool::Ios { xcrun } if target.reach.exec.is_remote() => {
            // simctl expects a file path. Keep its diagnostics away from
            // the image stream and clean up on failure or disconnect.
            const CAPTURE: &str = r#"set -eu
umask 077
folder=$(/usr/bin/mktemp -d "${TMPDIR:-/tmp}/rein-device.XXXXXXXX")
trap 'rm -f "$folder/screen.jpg"; rmdir "$folder"' EXIT
trap 'exit 1' HUP INT TERM
"$1" simctl io "$2" screenshot --type=jpeg "$folder/screen.jpg" >&2
/bin/cat "$folder/screen.jpg"
"#;
            let args = [
                "-c".to_owned(),
                CAPTURE.to_owned(),
                "rein-device".to_owned(),
                xcrun.to_string_lossy().into_owned(),
                raw_id.to_owned(),
            ];
            allowed()?;
            let bytes = target
                .run(Path::new("/bin/sh"), &args, CAPTURE_TIMEOUT)
                .await?
                .stdout;
            tokio::task::spawn_blocking(move || image::load_from_memory(&bytes))
                .await
                .map_err(|error| error.to_string())?
                .map_err(|error| format!("the screenshot could not be read: {error}"))?
        }
        TargetTool::Ios { xcrun } => {
            let file = tempfile::Builder::new()
                .prefix("rein-device-")
                .suffix(".jpg")
                .tempfile()
                .map_err(|error| format!("no room for a screenshot: {error}"))?;
            let args = vec![
                "simctl".to_owned(),
                "io".to_owned(),
                raw_id.to_owned(),
                "screenshot".to_owned(),
                "--type=jpeg".to_owned(),
                file.path().to_string_lossy().into_owned(),
            ];
            allowed()?;
            target.run(xcrun, &args, CAPTURE_TIMEOUT).await?;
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
    permission: Option<crate::server::Permission>,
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
        let permission = crate::server::current_permission();
        let task = tokio::spawn(crate::server::while_authorized(
            permission.clone(),
            forward(Forward {
                stream_id,
                subscription,
                acked,
                sent: Arc::clone(&sent),
                opened,
                tx: self.tx.clone(),
                unclaimed_after: self.unclaimed_after,
            }),
        ));
        watches.insert(
            stream_id,
            Watching {
                permission,
                task,
                acks,
                sent,
            },
        );
        Ok((stream_id, WatchGate(gate)))
    }

    /// Opens a watch on `device_id` and queues its reply, which `reply`
    /// writes for the stream id, ahead of any still on it.
    pub(crate) async fn open(
        &self,
        service: &Arc<DeviceService>,
        device_id: &str,
        reply: impl FnOnce(u32) -> Outbound,
    ) -> Result<(), ProtoError> {
        let subscription = service.watch(device_id).await?;
        let (stream_id, gate) = self.start(subscription)?;
        if reply(stream_id).announce_stream(&self.tx).await {
            gate.open();
        } else {
            self.stop(stream_id);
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
            if watching
                .permission
                .as_ref()
                .is_some_and(|grant| grant.check().is_err())
            {
                watching.task.abort();
                return;
            }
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
                    })).for_watch()).await;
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
                        })).for_watch()).await;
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
                if tx
                    .send(Outbound::Binary(frame.encode()).for_watch())
                    .await
                    .is_err()
                {
                    return;
                }
                if sent == 1 {
                    first_sent = Some(Instant::now());
                }
            }
            StreamEvent::Ended(reason) => {
                let _ = tx.send(Outbound::Text(end(reason)).for_watch()).await;
                return;
            }
        }
    }
}

#[cfg(all(test, unix))]
mod tests;
