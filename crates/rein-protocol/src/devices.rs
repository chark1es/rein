//! Simulators, emulators and Android phones beside a thread (ADR-153).
//!
//! The daemon lists the devices its computer can reach: Android emulators and
//! phones through `adb`, the Android Virtual Devices `emulator` can start, and
//! iOS Simulators through `xcrun simctl` on a Mac. A client watches one
//! device's screen with [`DevicesRequest::Watch`]; the daemon then sends its
//! screen as JPEG stills in binary [`crate::BinaryKind::DeviceFrame`] frames on
//! the returned stream id, at most [`DEVICE_MAX_FPS`] a second and only while
//! some connection watches. Input (tap, swipe, text, keys, rotate) reaches
//! Android devices through `adb shell input` and iOS Simulators through
//! `serve-sim`, when that is installed beside them.
//!
//! A person with admin access can add **device hosts**: other computers this
//! one reaches over SSH. Their devices are listed with the local ones, with
//! `<host id>/<device id>` as their id, so every request names a device with
//! one string whichever computer it is on.
//!
//! Everything sits behind the computer's Labs switch **Devices**, off by
//! default. A second switch, **Agents can use devices**, lists the
//! `device_*` tools to the agents rein runs on this computer.

use crate::device_providers::{
    DeviceLease, DeviceProviderEntry, DeviceProviderSetup, DeviceProviderToken,
};
use crate::ids::ThreadId;
use crate::ts::TS;
use serde::{Deserialize, Serialize};

/// Most stills a watched device sends in one second.
pub const DEVICE_MAX_FPS: u32 = 4;

/// Longest side of a still, in pixels; larger screens are scaled down.
pub const DEVICE_FRAME_MAX_SIDE: u32 = 1280;

/// Largest still the daemon sends; it lowers the JPEG quality until a still
/// fits. Well under the secure transport's 512 KiB frame.
pub const DEVICE_FRAME_MAX_BYTES: usize = 400 * 1024;

/// Longest text one [`DeviceInput::Text`] may type.
pub const DEVICE_TEXT_MAX: usize = 1000;

/// The operating system a device runs.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DevicePlatform {
    /// Android.
    Android,
    /// iOS (a Simulator).
    Ios,
}

/// What sort of device it is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKind {
    /// An Android emulator (a running one or an AVD that can start).
    Emulator,
    /// An iOS Simulator.
    Simulator,
    /// A phone or tablet connected over USB or wireless debugging.
    Physical,
}

/// Whether a device can show its screen now.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviceState {
    /// Running; its screen can be watched.
    Running,
    /// Starting up.
    Booting,
    /// Off; [`DevicesRequest::Start`] starts it.
    Off,
    /// The phone has not accepted this computer's USB debugging key.
    Unauthorized,
    /// `adb` sees it but cannot talk to it.
    Offline,
}

/// One device this computer can reach.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceSummary {
    /// Stable id: the `adb` serial, the Simulator's UDID, or `avd:<name>`
    /// for an Android Virtual Device that is not running. On a device host it
    /// starts with the host's id and a slash.
    pub id: String,
    /// The name to show (the AVD or Simulator name, or the phone's model).
    pub name: String,
    /// Its operating system.
    pub platform: DevicePlatform,
    /// What sort of device it is.
    pub kind: DeviceKind,
    /// Whether it is running.
    pub state: DeviceState,
    /// The OS version, when known (`15`, `iOS 18.2`).
    #[serde(default)]
    pub os_version: Option<String>,
    /// Whether rein can send it taps, swipes, text and keys. An iOS
    /// Simulator takes them only where `serve-sim` is installed.
    #[serde(default)]
    pub accepts_input: bool,
    /// The Android Virtual Device behind an emulator, running or not, so a
    /// view can follow `avd:<name>` to the emulator serial it starts as.
    /// Absent from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub avd: Option<String>,
    /// The device host or provider it is on; absent for this computer's own
    /// devices.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub host: Option<String>,
    /// How long it may run and whether that costs money, for a device
    /// provider's device. Absent for any other.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub lease: Option<DeviceLease>,
}

/// Longest name of a device host, in characters.
pub const DEVICE_HOST_LABEL_MAX: usize = 64;

/// Most device hosts one computer keeps.
pub const DEVICE_HOSTS_MAX: usize = 8;

/// Another computer whose devices this one reaches over SSH, as a person with
/// admin access saved it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceHostConfig {
    /// The id its devices' ids start with. The daemon chooses it.
    pub id: String,
    /// The name to show.
    pub label: String,
    /// What `ssh` is given: `user@host`, `host:port` or an alias from the
    /// SSH config of the account rein runs as. Never a password or a key.
    pub target: String,
}

/// Whether a device host answers.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviceHostState {
    /// Its first listing has not finished.
    Connecting,
    /// Its last listing worked.
    Ready,
    /// `ssh` could not reach it, or it is not a Mac or Linux computer.
    Unreachable,
}

/// One device host in a listing. Its address is left out: a connection that
/// may only look at the list does not learn it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceHostView {
    /// Its id, as in [`DeviceSummary::host`].
    pub id: String,
    /// The name to show.
    pub label: String,
    /// Whether it answers.
    pub state: DeviceHostState,
    /// Why it does not, in `ssh`'s own words.
    #[serde(default)]
    pub message: Option<String>,
    /// Each tool and whether that computer has it; empty until it answers.
    #[serde(default)]
    pub tools: Vec<DeviceToolStatus>,
}

/// A device an agent opened in its thread's Device tab.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceOpen {
    /// The thread.
    pub thread_id: ThreadId,
    /// The device.
    pub device_id: String,
}

/// A command-line tool the device hub uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviceTool {
    /// Android SDK Platform-Tools' `adb`: Android emulators and phones.
    Adb,
    /// The Android Emulator: starting AVDs.
    Emulator,
    /// Xcode's `xcrun simctl`: iOS Simulators, macOS only.
    Simctl,
    /// `serve-sim`: input to iOS Simulators, macOS only.
    ServeSim,
    /// `agent-device`: the command an agent drives an open device with.
    AgentDevice,
}

/// Whether a tool is there.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviceToolState {
    /// Found.
    Found,
    /// Not found on `PATH`, under `ANDROID_HOME`, `ANDROID_SDK_ROOT` or the
    /// usual SDK folder.
    Missing,
    /// It does not exist on this operating system (`simctl` off macOS).
    Unsupported,
}

/// One tool's state.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceToolStatus {
    /// The tool.
    pub tool: DeviceTool,
    /// Whether it is there.
    pub state: DeviceToolState,
}

/// The devices one connection sees.
///
/// The Labs switches are not part of it: a listing can take seconds, and a
/// switch read before it started would be stale when it ends. They come
/// from [`DevicesRequest::Settings`] and the `devices_enabled` push.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DevicesView {
    /// Whether Devices was on when the listing ran. While off nothing is
    /// listed and no tool runs.
    pub enabled: bool,
    /// Each tool and whether it is there; empty while off.
    #[serde(default)]
    pub tools: Vec<DeviceToolStatus>,
    /// The devices, Android first, running first.
    #[serde(default)]
    pub devices: Vec<DeviceSummary>,
    /// What went wrong while listing, in the tools' own words (an `adb`
    /// server that did not start, a `simctl` that needs Xcode).
    #[serde(default)]
    pub problems: Vec<String>,
    /// Whether this connection may start, stop and send input to devices
    /// (it holds the `terminal` scope).
    #[serde(default)]
    pub control: bool,
    /// The device hosts, then the device providers, each in the order they
    /// were added. `problems` names the host of a problem that is not this
    /// computer's.
    #[serde(default)]
    pub hosts: Vec<DeviceHostView>,
    /// The devices agents have open, oldest first for each thread.
    #[serde(default)]
    pub open: Vec<DeviceOpen>,
}

/// The Labs switches and what this connection may do with them, read
/// without listing any device.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DevicesSettingsView {
    /// Settings → Labs → **Devices**.
    pub enabled: bool,
    /// Settings → Labs → **Agents can use devices**: the agents rein runs on
    /// this computer see the `device_*` tools.
    pub agent_tools: bool,
    /// Counts the changes since the daemon started. An answer or push with a
    /// lower number than one already seen on this connection is older.
    #[ts(type = "number")]
    pub revision: u64,
    /// Whether this connection may start, stop, watch and drive devices
    /// (`terminal`).
    pub control: bool,
    /// Whether this connection may change the switches (`admin`).
    pub editable: bool,
    /// The device hosts with their addresses, for a connection that may
    /// change them. Absent for any other, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub hosts: Option<Vec<DeviceHostConfig>>,
    /// The device providers, for a connection that may change them. Absent
    /// for any other, and from an older daemon.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub providers: Option<Vec<DeviceProviderEntry>>,
}

/// A key a device can be sent.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DeviceKey {
    /// Home.
    Home,
    /// Back.
    Back,
    /// Recent apps.
    Recents,
    /// Enter / Return.
    Enter,
    /// Backspace.
    Delete,
}

/// One input to a device. Positions are fractions of the screen as last
/// shown, from `0.0` (left, top) to `1.0` (right, bottom), so they do not
/// depend on how large the client draws it.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DeviceInput {
    /// A tap.
    Tap {
        /// Across, 0 to 1.
        x: f64,
        /// Down, 0 to 1.
        y: f64,
    },
    /// A drag from one point to another.
    Swipe {
        /// Start across, 0 to 1.
        from_x: f64,
        /// Start down, 0 to 1.
        from_y: f64,
        /// End across, 0 to 1.
        to_x: f64,
        /// End down, 0 to 1.
        to_y: f64,
        /// How long the drag takes, 50 to 5000 ms.
        duration_ms: u32,
    },
    /// Text typed into the focused field: printable ASCII and new lines,
    /// at most [`DEVICE_TEXT_MAX`] characters.
    Text {
        /// The text.
        text: String,
    },
    /// One key.
    Key {
        /// The key.
        key: DeviceKey,
    },
    /// Turns the screen between portrait and landscape.
    Rotate,
}

/// Why a device's screen stopped coming.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum DeviceStreamEnd {
    /// Settings → Labs → **Devices** was turned off.
    TurnedOff,
    /// The device stopped or was unplugged.
    DeviceGone,
    /// Taking a still kept failing.
    Failed {
        /// The tool's own words.
        message: String,
    },
}

/// One device operation.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum DevicesRequest {
    /// List the devices and tools. Answered with
    /// [`crate::ResponseBody::Devices`].
    List,
    /// Start an AVD (`avd:<name>`) or boot a Simulator. Answered with
    /// [`crate::ResponseBody::Ack`] once it is starting; list again to see
    /// it run.
    Start {
        /// The device.
        device_id: String,
    },
    /// Start a device provider's device that costs money (its
    /// [`DeviceLease::billed`]), which [`Self::Start`] refuses. Answered as
    /// [`Self::Start`] is.
    StartBilled {
        /// The device.
        device_id: String,
        /// The [`DeviceLease::max_minutes`] the person was shown and agreed
        /// to. Refused when the provider's limit is longer by now.
        approved_minutes: u32,
    },
    /// Stop a running emulator or Simulator. A phone cannot be stopped. A
    /// device provider's device is given back, also while it is starting.
    Stop {
        /// The device.
        device_id: String,
    },
    /// Watch a running device's screen. Answered with
    /// [`crate::ResponseBody::DeviceWatch`]; stills follow as `device_frame`
    /// binary frames on its stream id until [`Self::Unwatch`], the end of the
    /// connection, or [`crate::ServerFrame::DeviceStreamEnded`].
    Watch {
        /// The device.
        device_id: String,
    },
    /// Stop watching. Answered with [`crate::ResponseBody::Ack`].
    Unwatch {
        /// The stream id from `DeviceWatch`.
        stream_id: u32,
    },
    /// Send one input to a running device.
    Input {
        /// The device.
        device_id: String,
        /// The input.
        input: DeviceInput,
    },
    /// Read the Labs switches, without listing anything. Answered with
    /// [`crate::ResponseBody::DevicesSettings`] at once.
    Settings,
    /// Change the Labs switches. A field left out stays as it is. Answered
    /// with [`crate::ResponseBody::DevicesSettings`] once saved, without
    /// listing anything.
    SetSettings {
        /// Settings → Labs → **Devices**.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        enabled: Option<bool>,
        /// Settings → Labs → **Agents can use devices**.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        agent_tools: Option<bool>,
    },
    /// Add a device host, or change the one `id` names. Answered with
    /// [`crate::ResponseBody::DevicesSettings`] once saved; nothing connects
    /// until devices are listed.
    SaveHost {
        /// The host to change; left out to add one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        id: Option<String>,
        /// The name to show, at most [`DEVICE_HOST_LABEL_MAX`] characters.
        label: String,
        /// As [`DeviceHostConfig::target`].
        target: String,
    },
    /// Remove a device host: its screens end and rein stops connecting to it.
    /// Its devices keep running. Answered with
    /// [`crate::ResponseBody::DevicesSettings`].
    RemoveHost {
        /// The host.
        id: String,
    },
    /// Add a device provider, or change the one `id` names. Answered with
    /// [`crate::ResponseBody::DevicesSettings`] once saved; nothing starts.
    SaveProvider {
        /// The provider to change; left out to add one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        id: Option<String>,
        /// The name to show, at most [`DEVICE_HOST_LABEL_MAX`] characters.
        label: String,
        /// Where its devices come from. The kind of a saved one stays.
        setup: DeviceProviderSetup,
        /// Its access token; left out to keep the saved one.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "string")]
        token: Option<DeviceProviderToken>,
    },
    /// Remove a device provider: its devices are given back and its token is
    /// deleted. Answered with [`crate::ResponseBody::DevicesSettings`].
    RemoveProvider {
        /// The provider.
        id: String,
    },
}

impl DevicesRequest {
    /// The pairing scope a remote device needs to send this request.
    ///
    /// Listing the devices is a read. Watching a screen shows whatever is on
    /// it, a person's own USB phone included (messages, codes), like reading
    /// a terminal's output; driving one, or starting and stopping one, runs
    /// commands on the computer. All of those need what a terminal needs.
    pub fn required_scope(&self) -> crate::connect::PairScope {
        use crate::connect::PairScope::{Admin, Terminal, View};
        match self {
            Self::List | Self::Settings | Self::Unwatch { .. } => View,
            Self::Watch { .. }
            | Self::Start { .. }
            | Self::StartBilled { .. }
            | Self::Stop { .. }
            | Self::Input { .. } => Terminal,
            Self::SetSettings { .. }
            | Self::SaveHost { .. }
            | Self::RemoveHost { .. }
            | Self::SaveProvider { .. }
            | Self::RemoveProvider { .. } => Admin,
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::connect::PairScope;

    #[test]
    fn driving_a_device_needs_the_terminal_scope() {
        let id = || "emulator-5554".to_owned();
        assert_eq!(DevicesRequest::List.required_scope(), PairScope::View);
        assert_eq!(DevicesRequest::Settings.required_scope(), PairScope::View);
        assert_eq!(
            DevicesRequest::Watch { device_id: id() }.required_scope(),
            PairScope::Terminal,
            "a screen can show a person's own phone"
        );
        assert_eq!(
            DevicesRequest::Unwatch { stream_id: 1 }.required_scope(),
            PairScope::View
        );
        assert_eq!(
            DevicesRequest::Input {
                device_id: id(),
                input: DeviceInput::Tap { x: 0.5, y: 0.5 }
            }
            .required_scope(),
            PairScope::Terminal
        );
        assert_eq!(
            DevicesRequest::Start { device_id: id() }.required_scope(),
            PairScope::Terminal
        );
        assert_eq!(
            DevicesRequest::SetSettings {
                enabled: Some(true),
                agent_tools: None
            }
            .required_scope(),
            PairScope::Admin
        );
        // A device host is a computer rein signs in to.
        assert_eq!(
            DevicesRequest::SaveHost {
                id: None,
                label: "Mac mini".into(),
                target: "me@mini".into()
            }
            .required_scope(),
            PairScope::Admin
        );
        assert_eq!(
            DevicesRequest::RemoveHost { id: "mini".into() }.required_scope(),
            PairScope::Admin
        );
        // A provider holds a token and can spend money.
        assert_eq!(
            DevicesRequest::RemoveProvider { id: "eas.1".into() }.required_scope(),
            PairScope::Admin
        );
        assert_eq!(
            DevicesRequest::StartBilled {
                device_id: "eas.1/ios-1".into(),
                approved_minutes: 30
            }
            .required_scope(),
            PairScope::Terminal
        );
    }

    #[test]
    fn inputs_read_as_tagged_json() {
        let input: DeviceInput =
            serde_json::from_value(serde_json::json!({"type": "key", "key": "home"})).unwrap();
        assert_eq!(
            input,
            DeviceInput::Key {
                key: DeviceKey::Home
            }
        );
        let request: DevicesRequest =
            serde_json::from_value(serde_json::json!({"type": "set_settings", "enabled": true}))
                .unwrap();
        assert_eq!(
            request,
            DevicesRequest::SetSettings {
                enabled: Some(true),
                agent_tools: None
            }
        );
    }

    #[test]
    fn a_device_without_the_newer_fields_still_reads() {
        let device: DeviceSummary = serde_json::from_value(serde_json::json!({
            "id": "emulator-5554",
            "name": "Pixel 8",
            "platform": "android",
            "kind": "emulator",
            "state": "running"
        }))
        .unwrap();
        assert_eq!(device.os_version, None);
        assert!(!device.accepts_input);
        assert_eq!(device.host, None);
        assert_eq!(device.lease, None);
        let view: DevicesView =
            serde_json::from_value(serde_json::json!({"enabled": true})).unwrap();
        assert!(view.hosts.is_empty() && view.open.is_empty());
    }

    const _: () = assert!(DEVICE_FRAME_MAX_BYTES < 512 * 1024 - crate::BINARY_HEADER_LEN);
}
