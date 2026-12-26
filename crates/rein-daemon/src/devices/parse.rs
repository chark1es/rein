//! Reading what `adb`, `emulator` and `simctl` print (ADR-153).

use rein_protocol::{DeviceKind, DevicePlatform, DeviceState, DeviceSummary};
use serde::Deserialize;

/// One line of `adb devices -l`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AdbDevice {
    /// The serial `adb -s` takes.
    pub serial: String,
    /// What `adb` says about it.
    pub state: DeviceState,
    /// `model:` with underscores as spaces, when listed.
    pub model: Option<String>,
}

impl AdbDevice {
    /// Whether it is an emulator rather than a phone.
    pub fn is_emulator(&self) -> bool {
        is_emulator_serial(&self.serial)
    }
}

/// Whether `serial` is an emulator's: its console port, which the next
/// emulator to start can take.
pub fn is_emulator_serial(serial: &str) -> bool {
    serial.starts_with("emulator-")
}

/// Whether `value` is safe to pass as an `adb -s` serial or a Simulator id:
/// no leading dash (it would read as a flag), no spaces or control
/// characters, and not absurdly long.
pub fn plausible_id(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | ':' | '_' | '-' | '[' | ']'))
}

/// Whether `value` is an AVD name the emulator accepts.
pub fn plausible_avd(value: &str) -> bool {
    !value.is_empty()
        && value.len() <= 128
        && !value.starts_with('-')
        && value
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-'))
}

/// Parses `adb devices -l`.
///
/// Skips the header and the `* daemon …` lines `adb` prints when it starts
/// its server.
pub fn adb_devices(output: &str) -> Vec<AdbDevice> {
    output
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty() && !line.starts_with('*') && !line.starts_with("List of"))
        .filter_map(|line| {
            let mut words = line.split_whitespace();
            let serial = words.next()?;
            let state = words.next()?;
            if !plausible_id(serial) {
                return None;
            }
            let state = match state {
                "device" => DeviceState::Running,
                "unauthorized" => DeviceState::Unauthorized,
                "authorizing" | "connecting" => DeviceState::Booting,
                _ => DeviceState::Offline,
            };
            let model = words
                .find_map(|word| word.strip_prefix("model:"))
                .map(|model| model.replace('_', " "));
            Some(AdbDevice {
                serial: serial.to_owned(),
                state,
                model,
            })
        })
        .collect()
}

/// Parses `emulator -list-avds`: one name a line, with the emulator's own
/// `INFO | …` chatter left out.
pub fn avd_names(output: &str) -> Vec<String> {
    let mut names: Vec<String> = output
        .lines()
        .map(str::trim)
        .filter(|line| plausible_avd(line))
        .map(str::to_owned)
        .collect();
    names.dedup();
    names
}

/// Parses `adb -s <serial> emu avd name`: the name, then `OK`.
pub fn emu_avd_name(output: &str) -> Option<String> {
    output
        .lines()
        .map(str::trim)
        .find(|line| !line.is_empty() && *line != "OK")
        .filter(|line| plausible_avd(line))
        .map(str::to_owned)
}

/// Parses `adb shell getprop`: `[key]: [value]` lines.
pub fn getprop(output: &str) -> std::collections::HashMap<String, String> {
    output
        .lines()
        .filter_map(|line| {
            let line = line.trim();
            let (key, value) = line.strip_prefix('[')?.split_once("]: [")?;
            Some((key.to_owned(), value.strip_suffix(']')?.to_owned()))
        })
        .collect()
}

#[derive(Deserialize)]
struct SimctlList {
    #[serde(default)]
    devices: std::collections::BTreeMap<String, Vec<SimctlDevice>>,
}

#[derive(Deserialize)]
#[serde(rename_all = "camelCase")]
struct SimctlDevice {
    udid: String,
    name: String,
    state: String,
    #[serde(default = "available_by_default")]
    is_available: bool,
}

fn available_by_default() -> bool {
    true
}

/// `com.apple.CoreSimulator.SimRuntime.iOS-18-2` → `iOS 18.2`; `None` for
/// a runtime that is not iOS (watchOS, tvOS, visionOS).
fn ios_runtime(key: &str) -> Option<String> {
    let tail = key.rsplit('.').next()?;
    let version = tail.strip_prefix("iOS-")?;
    Some(format!("iOS {}", version.replace('-', ".")))
}

/// Parses `xcrun simctl list -j devices`: the available iOS Simulators.
pub fn simctl_devices(json: &str) -> Result<Vec<DeviceSummary>, String> {
    let list: SimctlList = serde_json::from_str(json)
        .map_err(|error| format!("simctl printed a list rein cannot read: {error}"))?;
    let mut devices = Vec::new();
    for (runtime, entries) in list.devices {
        let Some(version) = ios_runtime(&runtime) else {
            continue;
        };
        for device in entries {
            if !device.is_available || !plausible_id(&device.udid) {
                continue;
            }
            let state = match device.state.as_str() {
                "Booted" => DeviceState::Running,
                "Booting" => DeviceState::Booting,
                _ => DeviceState::Off,
            };
            devices.push(DeviceSummary {
                id: device.udid,
                name: device.name,
                platform: DevicePlatform::Ios,
                kind: DeviceKind::Simulator,
                state,
                os_version: Some(version.clone()),
                accepts_input: false,
                avd: None,
                host: None,
                lease: None,
            });
        }
    }
    Ok(devices)
}

#[cfg(test)]
mod tests {
    use super::*;

    const ADB_DEVICES: &str = "\
* daemon not running; starting now at tcp:5037
* daemon started successfully
List of devices attached
emulator-5554          device product:sdk_gphone64_x86_64 model:sdk_gphone64_x86_64 device:emu64xa transport_id:1
R58M123ABC             unauthorized usb:1-1 transport_id:2
192.168.1.5:41235      device product:husky model:Pixel_8_Pro device:husky transport_id:3
adb-XYZ._adb-tls-connect._tcp offline transport_id:4
-evil                  device

";

    #[test]
    fn reads_adb_devices_and_skips_the_server_chatter() {
        let devices = adb_devices(ADB_DEVICES);
        assert_eq!(devices.len(), 4);
        assert_eq!(devices[0].serial, "emulator-5554");
        assert!(devices[0].is_emulator());
        assert_eq!(devices[0].state, DeviceState::Running);
        assert_eq!(devices[0].model.as_deref(), Some("sdk gphone64 x86 64"));
        assert_eq!(devices[1].state, DeviceState::Unauthorized);
        assert_eq!(devices[1].model, None);
        assert_eq!(devices[2].model.as_deref(), Some("Pixel 8 Pro"));
        assert!(!devices[2].is_emulator());
        assert_eq!(devices[3].state, DeviceState::Offline);
    }

    #[test]
    fn reads_avd_names_without_the_emulators_info_lines() {
        let out = "INFO    | Storing crashdata in: /tmp/android/emu-crash.db\nPixel_8_API_35\nTablet-34\n\n";
        assert_eq!(avd_names(out), vec!["Pixel_8_API_35", "Tablet-34"]);
    }

    #[test]
    fn reads_the_running_emulators_avd_name() {
        assert_eq!(
            emu_avd_name("Pixel_8_API_35\r\nOK\r\n").as_deref(),
            Some("Pixel_8_API_35")
        );
        assert_eq!(emu_avd_name("OK\n"), None);
    }

    #[test]
    fn reads_ios_simulators_and_leaves_other_runtimes_out() {
        let json = r#"{"devices": {
            "com.apple.CoreSimulator.SimRuntime.iOS-18-2": [
                {"udid": "A1B2C3D4-0000-1111-2222-333344445555", "name": "iPhone 16", "state": "Booted", "isAvailable": true},
                {"udid": "B1B2C3D4-0000-1111-2222-333344445555", "name": "iPad Air", "state": "Shutdown", "isAvailable": true},
                {"udid": "C1B2C3D4-0000-1111-2222-333344445555", "name": "iPhone 8", "state": "Shutdown", "isAvailable": false}
            ],
            "com.apple.CoreSimulator.SimRuntime.watchOS-11-0": [
                {"udid": "D1B2C3D4-0000-1111-2222-333344445555", "name": "Apple Watch", "state": "Shutdown", "isAvailable": true}
            ]
        }}"#;
        let devices = simctl_devices(json).unwrap();
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, "iPhone 16");
        assert_eq!(devices[0].state, DeviceState::Running);
        assert_eq!(devices[0].os_version.as_deref(), Some("iOS 18.2"));
        assert!(!devices[0].accepts_input);
        assert_eq!(devices[1].state, DeviceState::Off);
        assert!(simctl_devices("not json").is_err());
    }

    #[test]
    fn reads_getprop_lines() {
        let props = getprop(
            "[ro.build.version.release]: [15]\n[sys.boot_completed]: [1]\nnoise\n[ro.product.model]: [Pixel 8]\n",
        );
        assert_eq!(props["ro.build.version.release"], "15");
        assert_eq!(props["sys.boot_completed"], "1");
        assert_eq!(props["ro.product.model"], "Pixel 8");
        assert_eq!(props.len(), 3);
    }

    #[test]
    fn ids_that_read_as_flags_or_carry_spaces_are_refused() {
        assert!(plausible_id("emulator-5554"));
        assert!(plausible_id("192.168.1.5:5555"));
        assert!(!plausible_id("-s"));
        assert!(!plausible_id("a b"));
        assert!(!plausible_id("a;b"));
        assert!(!plausible_avd("Pixel 8"));
        assert!(!plausible_avd("-wipe-data"));
    }
}
