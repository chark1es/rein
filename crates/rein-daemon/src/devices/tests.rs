//! The device hub against a fake `adb` and `emulator` on `PATH` (ADR-153).
//!
//! The fakes are shell scripts that write each call's arguments, one per
//! line after a `---` line, to a log when they start, and the whole call to
//! a second log when they finish, and answer like the real tools from files
//! the test controls. `input-delay` makes each `input` call sleep first.
//! [`Fake::hold`] stops a named step until [`Fake::release`], so a test can
//! act while a tool is part-way and know where it is.
//! Unix only: they are `sh` scripts.

use std::os::unix::fs::PermissionsExt;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use rein_mcp::provider::{ToolCallContext, ToolProvider};
use rein_mcp::session::McpScope;
use rein_protocol::{
    BinaryFrame, BinaryKind, DeviceInput, DeviceKey, DeviceKind, DeviceState, DeviceStreamEnd,
    HarnessKind, HostId, ServerFrame, ThreadId,
};
use tokio::sync::mpsc;

use super::frame::tests::raw_screencap;
use super::toolchain::ToolEnv;
use super::tools::DeviceToolsProvider;
use super::*;
use crate::mcp_server::AgentToolSettingsStore;

const SIMULATOR: &str = "A1B2C3D4-0000-1111-2222-333344445555";

const SIMCTL_DEVICES: &str = r#"{"devices": {
    "com.apple.CoreSimulator.SimRuntime.iOS-18-2": [
        {"udid": "A1B2C3D4-0000-1111-2222-333344445555", "name": "iPhone 16", "state": "Booted", "isAvailable": true}
    ]
}}"#;

const ADB_DEVICES: &str = "List of devices attached
emulator-5554          device product:sdk_gphone64 model:sdk_gphone64 transport_id:1
R58M123ABC             unauthorized usb:1-1 transport_id:2
";

struct Fake {
    dir: tempfile::TempDir,
}

impl Fake {
    fn new() -> Self {
        let dir = tempfile::tempdir().unwrap();
        let fake = Self { dir };
        let log = fake.log_path();
        let screen = fake.dir.path().join("screen.raw");
        let devices = fake.dir.path().join("devices.txt");
        std::fs::write(&devices, ADB_DEVICES).unwrap();
        fake.script(
            "bin/adb",
            &format!(
                r#"#!/bin/sh
printf '%s\n' --- "$@" >> '{log}'
{hold}
if [ "$*" = "devices -l" ] && [ -f '{dir}/fail-devices' ]; then echo 'error: protocol fault (no status)' >&2; exit 1; fi
case "$*" in
  "devices -l") hold devices ;;
  *" exec-out screencap") hold screencap ;;
esac
if [ "$4" = input ]; then hold "input-$5"; fi
if [ "$4" = input ] && [ -f '{dir}/input-delay' ]; then sleep "$(cat '{dir}/input-delay')"; fi
case "$*" in
  "devices -l") cat '{devices}' ;;
  *" shell getprop") printf '[ro.build.version.release]: [15]\n[sys.boot_completed]: [1]\n[ro.product.model]: [sdk_gphone64]\n' ;;
  *" emu avd name") printf '%s\r\nOK\r\n' "$(cat '{dir}/avd-name' 2>/dev/null || echo Pixel_8_API_35)" ;;
  *" exec-out screencap") cat '{screen}' ;;
  *" exec-out screencap -p") cat '{dir}/screen.png' ;;
  *" settings get system user_rotation") printf '0\n' ;;
esac
printf '%s\n' "$*" >> '{dir}/done.log'
"#,
                log = log.display(),
                dir = fake.dir.path().display(),
                devices = devices.display(),
                screen = screen.display(),
                hold = fake.hold_fn(),
            ),
        );
        fake.script(
            "sdk/emulator/emulator",
            &format!(
                r#"#!/bin/sh
printf '%s\n' --- emulator "$@" >> '{log}'
{hold}
if [ "$*" = "-list-avds" ] && [ -f '{dir}/fail-avds' ]; then echo 'emulator: timed out' >&2; exit 1; fi
case "$*" in
  "-list-avds") hold list-avds; printf 'INFO    | Storing crashdata in: /tmp/x\nPixel_8_API_35\nTablet_34\n' ;;
esac
"#,
                log = log.display(),
                dir = fake.dir.path().display(),
                hold = fake.hold_fn(),
            ),
        );
        // Found only where the environment says macOS (`Fake::mac_env`).
        fake.script(
            "bin/xcrun",
            &format!(
                r#"#!/bin/sh
printf '%s\n' --- xcrun "$@" >> '{log}'
if [ "$*" = "simctl list -j devices" ]; then
  if [ -f '{dir}/fail-simctl' ]; then echo 'simctl: timed out' >&2; exit 1; fi
  cat '{dir}/simctl.json'
fi
"#,
                log = log.display(),
                dir = fake.dir.path().display(),
            ),
        );
        std::fs::write(fake.dir.path().join("simctl.json"), SIMCTL_DEVICES).unwrap();
        fake.screen([10, 20, 30, 255]);
        fake
    }

    /// The fakes' `hold <step>`: while `hold-<step>` exists the call marks
    /// itself `held-<step>` and waits.
    fn hold_fn(&self) -> String {
        let dir = self.dir.path().display();
        format!(
            r#"hold() {{ if [ -f '{dir}/hold-'"$1" ]; then : > '{dir}/held-'"$1"; while [ -f '{dir}/hold-'"$1" ]; do sleep 0.01; done; fi; }}"#
        )
    }

    /// Stops the next calls of `step` (`devices`, `screencap`, `list-avds`,
    /// `input-text`, `input-keyevent`, ...) until [`Self::release`].
    fn hold(&self, step: &str) {
        std::fs::write(self.dir.path().join(format!("hold-{step}")), "").unwrap();
    }

    /// Waits until a call of `step` is held.
    async fn held(&self, step: &str) {
        let marker = self.dir.path().join(format!("held-{step}"));
        eventually(|| marker.exists()).await;
    }

    fn release(&self, step: &str) {
        std::fs::remove_file(self.dir.path().join(format!("hold-{step}"))).unwrap();
    }

    fn script(&self, rel: &str, body: &str) {
        let path = self.dir.path().join(rel);
        std::fs::create_dir_all(path.parent().unwrap()).unwrap();
        std::fs::write(&path, body).unwrap();
        std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    fn log_path(&self) -> PathBuf {
        self.dir.path().join("calls.log")
    }

    /// A 100×200 screen in one colour.
    fn screen(&self, rgba: [u8; 4]) {
        let raw = raw_screencap(100, 200, rgba);
        let staged = self.dir.path().join("screen.tmp");
        std::fs::write(&staged, raw).unwrap();
        std::fs::rename(staged, self.dir.path().join("screen.raw")).unwrap();
    }

    /// Every call so far, as argument lists.
    fn calls(&self) -> Vec<Vec<String>> {
        let log = std::fs::read_to_string(self.log_path()).unwrap_or_default();
        let mut calls = Vec::new();
        for line in log.lines() {
            if line == "---" {
                calls.push(Vec::new());
            } else if let Some(call) = calls.last_mut() {
                call.push(line.to_owned());
            }
        }
        calls
    }

    /// Each finished call, whole, in the order they finished.
    fn finished(&self) -> Vec<String> {
        std::fs::read_to_string(self.dir.path().join("done.log"))
            .unwrap_or_default()
            .lines()
            .map(str::to_owned)
            .collect()
    }

    /// The `input` calls that started, as the words after `shell`.
    fn inputs(&self) -> Vec<Vec<String>> {
        self.calls()
            .into_iter()
            .filter(|call| call.get(3).map(String::as_str) == Some("input"))
            .map(|call| call[3..].to_vec())
            .collect()
    }

    /// Makes every `input` call take `seconds`.
    fn slow_input(&self, seconds: &str) {
        std::fs::write(self.dir.path().join("input-delay"), seconds).unwrap();
    }

    fn captures(&self) -> usize {
        self.calls()
            .iter()
            .filter(|call| call.iter().any(|arg| arg == "screencap"))
            .count()
    }

    fn env(&self) -> ToolEnv {
        ToolEnv {
            path: Some(std::env::join_paths([self.dir.path().join("bin")]).unwrap()),
            android_home: Some(self.dir.path().join("sdk")),
            os: "linux",
            has_display: false,
            ..ToolEnv::default()
        }
    }

    /// A Mac's environment: `xcrun simctl` is found too.
    fn mac_env(&self) -> ToolEnv {
        ToolEnv {
            os: "macos",
            ..self.env()
        }
    }

    /// Creates `name` in the fake's folder: a switch its scripts read.
    fn set(&self, name: &str, contents: &str) {
        std::fs::write(self.dir.path().join(name), contents).unwrap();
    }

    /// Removes the switch `name`.
    fn unset(&self, name: &str) {
        std::fs::remove_file(self.dir.path().join(name)).unwrap();
    }

    /// Moves the fake tool at `rel` away, as if uninstalled, or back.
    fn uninstall(&self, rel: &str, gone: bool) {
        let path = self.dir.path().join(rel);
        let away = path.with_extension("gone");
        if gone {
            std::fs::rename(&path, &away).unwrap();
        } else {
            std::fs::rename(&away, &path).unwrap();
        }
    }

    fn service(&self, data: &Path, enabled: bool) -> Arc<DeviceService> {
        self.service_at(data, enabled, Duration::from_millis(20))
    }

    fn service_at(&self, data: &Path, enabled: bool, interval: Duration) -> Arc<DeviceService> {
        let service = DeviceService::new(data, self.env(), Timing { interval });
        if enabled {
            service.set_settings(Some(true), None).unwrap();
        }
        service
    }
}

async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..1000 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the condition never held");
}

async fn next_outbound(rx: &mut mpsc::Receiver<Outbound>) -> Outbound {
    tokio::time::timeout(Duration::from_secs(5), rx.recv())
        .await
        .expect("a frame in time")
        .expect("the connection is open")
}

const EMULATOR: &str = "emulator-5554";

/// Opens a watch the way a client's request does, and returns its stream id
/// from the reply, which must come before any still.
async fn watch_on(
    conn: &ConnectionDevices,
    service: &Arc<DeviceService>,
    rx: &mut mpsc::Receiver<Outbound>,
) -> u32 {
    conn.open(service, EMULATOR, |id| format!("reply {id}"))
        .await
        .unwrap();
    match next_outbound(rx).await {
        Outbound::Text(text) => text
            .strip_prefix("reply ")
            .expect("the watch's reply")
            .parse()
            .unwrap(),
        Outbound::Binary(_) | Outbound::TunnelAck(_) | Outbound::Bulk(_) => {
            panic!("a still arrived before the reply that names its stream")
        }
    }
}

fn still(outbound: Outbound) -> BinaryFrame {
    match outbound {
        Outbound::Binary(bytes) => {
            let frame = BinaryFrame::decode(&bytes).unwrap();
            assert_eq!(frame.kind, BinaryKind::DeviceFrame);
            assert_eq!(&frame.payload[..2], &[0xff, 0xd8], "a JPEG");
            frame
        }
        Outbound::Text(text) | Outbound::Bulk(text) => panic!("expected a still, got {text}"),
        Outbound::TunnelAck(_) => panic!("expected a still, got a tunnel ack"),
    }
}

#[tokio::test]
async fn nothing_runs_while_devices_is_off() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), false);
    let listing = service.list().await;
    assert!(listing.devices.is_empty());
    assert!(fake.calls().is_empty(), "no tool ran: {:?}", fake.calls());
    assert!(service.watch("emulator-5554").await.is_err());
    assert!(
        service
            .input(
                "emulator-5554",
                DeviceInput::Key {
                    key: DeviceKey::Home
                },
                InputOrigin::Person,
            )
            .await
            .is_err()
    );
    assert!(fake.calls().is_empty());
}

#[tokio::test]
async fn lists_phones_running_emulators_and_avds_that_can_start() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let listing = service.list().await;
    assert!(listing.problems.is_empty(), "{:?}", listing.problems);
    let ids: Vec<_> = listing.devices.iter().map(|d| d.id.as_str()).collect();
    // Running first, then by name; the running AVD is listed once, as its
    // emulator.
    assert_eq!(ids, vec!["emulator-5554", "R58M123ABC", "avd:Tablet_34"]);
    let running = &listing.devices[0];
    assert_eq!(running.name, "Pixel 8 API 35");
    assert_eq!(running.kind, DeviceKind::Emulator);
    assert_eq!(running.state, DeviceState::Running);
    assert_eq!(running.os_version.as_deref(), Some("15"));
    assert_eq!(running.avd.as_deref(), Some("Pixel_8_API_35"));
    assert_eq!(listing.devices[2].avd.as_deref(), Some("Tablet_34"));
    assert_eq!(listing.devices[1].avd, None);
    assert!(running.accepts_input);
    assert_eq!(listing.devices[2].state, DeviceState::Off);
    assert_eq!(listing.devices[1].state, DeviceState::Unauthorized);
    assert_eq!(listing.devices[1].kind, DeviceKind::Physical);
    assert!(!listing.devices[1].accepts_input);
}

#[tokio::test]
async fn the_settings_survive_a_restart() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    service.set_settings(None, Some(true)).unwrap();
    let mut changes = service.subscribe();
    service.set_settings(Some(false), None).unwrap();
    assert!(
        !changes.try_recv().unwrap().0.enabled,
        "every connection hears it"
    );
    service.set_settings(Some(true), None).unwrap();
    let again = fake.service(data.path(), false);
    assert_eq!(
        again.settings(),
        DeviceSettings {
            enabled: true,
            agent_tools: true
        }
    );
}

#[tokio::test]
async fn input_reaches_adb_as_separate_arguments_quoted_for_the_device() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    service
        .input(
            "emulator-5554",
            DeviceInput::Tap { x: 0.5, y: 0.5 },
            InputOrigin::Person,
        )
        .await
        .unwrap();
    service
        .input(
            "emulator-5554",
            DeviceInput::Text {
                text: "a b;reboot".into(),
            },
            InputOrigin::Person,
        )
        .await
        .unwrap();
    let calls = fake.calls();
    let shell: Vec<_> = calls
        .iter()
        .filter(|call| call.get(2).map(String::as_str) == Some("shell") && call[3] == "input")
        .collect();
    // The screen is 100×200: the middle is (50, 100).
    assert_eq!(
        shell[0],
        &vec!["-s", "emulator-5554", "shell", "input", "tap", "50", "100"]
    );
    // One argument, quoted for the device's sh, so `;reboot` stays text.
    assert_eq!(
        shell[1],
        &vec![
            "-s",
            "emulator-5554",
            "shell",
            "input",
            "text",
            "'a%sb;reboot'"
        ]
    );
}

#[tokio::test]
async fn rotate_reads_the_rotation_and_turns_it() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    service
        .input("emulator-5554", DeviceInput::Rotate, InputOrigin::Person)
        .await
        .unwrap();
    let calls = fake.calls();
    let last = calls.last().unwrap();
    assert_eq!(
        last,
        &vec![
            "-s",
            "emulator-5554",
            "shell",
            "settings",
            "put",
            "system",
            "user_rotation",
            "1"
        ]
    );
}

#[tokio::test]
async fn a_device_no_listing_named_is_refused_before_any_command() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    for id in ["emulator-9999", "-s", "a;b"] {
        assert!(
            service
                .input(
                    id,
                    DeviceInput::Key {
                        key: DeviceKey::Back
                    },
                    InputOrigin::Person,
                )
                .await
                .is_err()
        );
    }
    assert!(
        fake.calls()
            .iter()
            .all(|call| !call.iter().any(|arg| arg == "input")),
        "no input ran"
    );
    // An unauthorised phone is listed but not running.
    assert!(service.watch("R58M123ABC").await.is_err());
}

#[tokio::test]
async fn a_stream_runs_while_watched_and_stops_with_its_last_watcher() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let (tx, mut rx) = mpsc::channel(16);
    let conn = ConnectionDevices::new(tx.clone());
    let stream_id = watch_on(&conn, &service, &mut rx).await;
    let frame = still(next_outbound(&mut rx).await);
    assert_eq!(frame.stream_id, stream_id);
    assert_eq!(frame.seq, 1);
    assert_eq!(service.active_streams(), 1);

    // A second connection shares the same capture loop.
    let (tx2, mut rx2) = mpsc::channel(16);
    let other = ConnectionDevices::new(tx2);
    watch_on(&other, &service, &mut rx2).await;
    still(next_outbound(&mut rx2).await);
    assert_eq!(service.active_streams(), 1);

    assert_eq!(conn.open_count(), 1);
    conn.stop(stream_id);
    assert_eq!(conn.open_count(), 0);
    tokio::time::sleep(Duration::from_millis(100)).await;
    assert_eq!(service.active_streams(), 1, "the other watcher keeps it");

    drop(other);
    eventually(|| service.active_streams() == 0).await;
    let captures = fake.captures();
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert_eq!(
        fake.captures(),
        captures,
        "no capture after the last watcher"
    );
}

#[tokio::test]
async fn an_unchanged_screen_sends_nothing_and_a_slow_client_gets_the_newest_still() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let (tx, mut rx) = mpsc::channel(16);
    let conn = ConnectionDevices::new(tx);
    let stream_id = watch_on(&conn, &service, &mut rx).await;
    assert_eq!(still(next_outbound(&mut rx).await).seq, 1);

    // The screen stays the same: captures go on, stills do not.
    let before = fake.captures();
    eventually(|| fake.captures() >= before + 3).await;
    assert!(rx.try_recv().is_err(), "nothing for an unchanged screen");

    fake.screen([200, 0, 0, 255]);
    assert_eq!(still(next_outbound(&mut rx).await).seq, 2);

    // Two stills are in flight and none drawn: the next change waits.
    fake.screen([0, 200, 0, 255]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    fake.screen([0, 0, 200, 255]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    assert!(
        rx.try_recv().is_err(),
        "the client has not drawn the others"
    );

    // Drawing them lets the held still through, and the newest screen right
    // after it, never each one it missed: nothing was captured while the
    // client had no room.
    conn.ack(stream_id, 2);
    assert_eq!(still(next_outbound(&mut rx).await).seq, 3);
    let next = still(next_outbound(&mut rx).await);
    assert_eq!(next.seq, 4);
    let image = image::load_from_memory(&next.payload).unwrap().to_rgb8();
    let pixel = image.get_pixel(0, 0).0;
    assert!(
        pixel[2] > 150 && pixel[1] < 60,
        "the newest screen: {pixel:?}"
    );
}

#[tokio::test]
async fn turning_devices_off_ends_every_stream() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let (tx, mut rx) = mpsc::channel(16);
    let conn = ConnectionDevices::new(tx);
    let stream_id = watch_on(&conn, &service, &mut rx).await;
    still(next_outbound(&mut rx).await);
    service.set_settings(Some(false), None).unwrap();
    let ended = loop {
        match next_outbound(&mut rx).await {
            Outbound::Text(text) => break serde_json::from_str::<ServerFrame>(&text).unwrap(),
            Outbound::Binary(_) | Outbound::TunnelAck(_) | Outbound::Bulk(_) => continue,
        }
    };
    assert!(matches!(
        ended,
        ServerFrame::DeviceStreamEnded { stream_id: id, reason: DeviceStreamEnd::TurnedOff } if id == stream_id
    ));
    eventually(|| service.active_streams() == 0).await;
}

#[tokio::test]
async fn a_device_that_goes_away_ends_its_stream() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let (tx, mut rx) = mpsc::channel(16);
    let conn = ConnectionDevices::new(tx);
    watch_on(&conn, &service, &mut rx).await;
    still(next_outbound(&mut rx).await);
    // Unplugged: adb lists nothing and the screenshot is empty.
    std::fs::write(
        fake.dir.path().join("devices.txt"),
        "List of devices attached\n",
    )
    .unwrap();
    std::fs::write(fake.dir.path().join("screen.raw"), b"").unwrap();
    let ended = loop {
        match next_outbound(&mut rx).await {
            Outbound::Text(text) => break serde_json::from_str::<ServerFrame>(&text).unwrap(),
            Outbound::Binary(_) | Outbound::TunnelAck(_) | Outbound::Bulk(_) => continue,
        }
    };
    assert!(matches!(
        ended,
        ServerFrame::DeviceStreamEnded {
            reason: DeviceStreamEnd::DeviceGone,
            ..
        }
    ));
}

#[tokio::test]
async fn a_failed_listing_keeps_the_last_devices_and_input_still_reaches_them() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let listing = service.list().await;
    assert!(listing.devices.iter().any(|d| d.id == EMULATOR));

    // adb's server restarts, or `simctl` times out while Xcode boots a
    // Simulator: the tool fails for a moment.
    std::fs::write(fake.dir.path().join("fail-devices"), "").unwrap();
    let listing = service.list().await;
    assert_eq!(listing.problems.len(), 1, "{:?}", listing.problems);
    let running = listing
        .devices
        .iter()
        .find(|d| d.id == EMULATOR)
        .expect("the emulator stays listed");
    assert_eq!(running.state, DeviceState::Running);
    assert!(
        !listing.devices.iter().any(|d| d.id == "avd:Pixel_8_API_35"),
        "the AVD it runs is not offered to start a second time"
    );
    service
        .input(
            EMULATOR,
            DeviceInput::Tap { x: 0.5, y: 0.5 },
            InputOrigin::Person,
        )
        .await
        .expect("input still reaches the running emulator");

    // A listing that works and no longer names it is believed.
    std::fs::remove_file(fake.dir.path().join("fail-devices")).unwrap();
    std::fs::write(
        fake.dir.path().join("devices.txt"),
        "List of devices attached\n",
    )
    .unwrap();
    let listing = service.list().await;
    assert!(listing.problems.is_empty(), "{:?}", listing.problems);
    assert!(!listing.devices.iter().any(|d| d.id == EMULATOR));
}

#[tokio::test]
async fn an_emulator_serial_taken_by_another_avd_while_adb_failed_is_not_stopped_or_tapped() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let listing = service.list().await;
    let first = listing.devices.iter().find(|d| d.id == EMULATOR).unwrap();
    assert_eq!(first.avd.as_deref(), Some("Pixel_8_API_35"));

    // adb fails to list, and meanwhile Pixel_8_API_35 stopped and Tablet_34
    // started on the same console port, so it took emulator-5554.
    fake.set("fail-devices", "");
    fake.set("avd-name", "Tablet_34");
    let listing = service.list().await;
    assert!(
        listing.devices.iter().any(|d| d.id == EMULATOR),
        "the last good row stays on screen"
    );

    let stop = service
        .stop(EMULATOR, InputOrigin::Person)
        .await
        .expect_err("Stop would end Tablet_34 under Pixel_8_API_35's name");
    assert_eq!(stop.code, ProtoErrorCode::Conflict, "{stop:?}");
    let tap = service
        .input(
            EMULATOR,
            DeviceInput::Tap { x: 0.5, y: 0.5 },
            InputOrigin::Person,
        )
        .await
        .expect_err("input would reach another emulator");
    assert_eq!(tap.code, ProtoErrorCode::Conflict, "{tap:?}");
    assert!(
        !fake
            .calls()
            .iter()
            .any(|call| call.iter().any(|arg| arg == "kill" || arg == "input")),
        "{:?}",
        fake.calls()
    );

    // A listing that works names the serial's AVD again and is believed.
    fake.unset("fail-devices");
    let listing = service.list().await;
    let now = listing.devices.iter().find(|d| d.id == EMULATOR).unwrap();
    assert_eq!(now.avd.as_deref(), Some("Tablet_34"));
    service
        .input(
            EMULATOR,
            DeviceInput::Tap { x: 0.5, y: 0.5 },
            InputOrigin::Person,
        )
        .await
        .expect("a confirmed emulator takes input");
}

#[tokio::test]
async fn a_stopped_emulator_stays_stopped_when_the_next_listing_fails() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    service.list().await;
    service
        .stop(EMULATOR, InputOrigin::Person)
        .await
        .expect("stopped");

    fake.set("fail-devices", "");
    let listing = service.list().await;
    assert!(
        !listing.devices.iter().any(|d| d.id == EMULATOR),
        "the stopped emulator came back from the remembered listing: {:?}",
        listing.devices
    );
    assert!(
        listing.devices.iter().any(|d| d.id == "avd:Pixel_8_API_35"),
        "its AVD can be started again"
    );
}

#[tokio::test]
async fn a_failed_simulator_listing_keeps_its_last_list_and_a_stopped_simulator_shows_off() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = DeviceService::new(
        data.path(),
        fake.mac_env(),
        Timing {
            interval: Duration::from_millis(20),
        },
    );
    service.set_settings(Some(true), None).unwrap();
    let state = |listing: &Listing| {
        listing
            .devices
            .iter()
            .find(|d| d.id == SIMULATOR)
            .map(|d| d.state)
    };
    assert_eq!(state(&service.list().await), Some(DeviceState::Running));

    // `simctl` times out while Xcode boots another Simulator.
    fake.set("fail-simctl", "");
    let listing = service.list().await;
    assert_eq!(listing.problems.len(), 1, "{:?}", listing.problems);
    assert_eq!(state(&listing), Some(DeviceState::Running));

    service
        .stop(SIMULATOR, InputOrigin::Person)
        .await
        .expect("shut down");
    assert!(
        fake.calls()
            .iter()
            .any(|call| call.iter().any(|arg| arg == "shutdown")),
        "{:?}",
        fake.calls()
    );
    assert_eq!(
        state(&service.list().await),
        Some(DeviceState::Off),
        "a failed listing does not show a stopped Simulator running"
    );
}

#[tokio::test]
async fn a_tool_that_goes_away_takes_its_remembered_devices_with_it() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let android = |listing: &Listing| -> Vec<String> {
        listing.devices.iter().map(|d| d.id.clone()).collect()
    };
    assert!(android(&service.list().await).contains(&EMULATOR.to_owned()));

    // adb is uninstalled: nothing it listed stays, and when it comes back
    // failing, nothing it listed before returns.
    fake.uninstall("bin/adb", true);
    assert_eq!(android(&service.list().await), Vec::<String>::new());
    fake.uninstall("bin/adb", false);
    fake.set("fail-devices", "");
    let ids = android(&service.list().await);
    assert!(!ids.contains(&EMULATOR.to_owned()), "{ids:?}");
    assert!(ids.contains(&"avd:Tablet_34".to_owned()), "{ids:?}");
    fake.unset("fail-devices");

    // The same for the emulator binary and the AVDs it listed.
    service.list().await;
    fake.uninstall("sdk/emulator/emulator", true);
    let ids = android(&service.list().await);
    assert!(!ids.iter().any(|id| id.starts_with("avd:")), "{ids:?}");
    fake.uninstall("sdk/emulator/emulator", false);
    fake.set("fail-avds", "");
    let ids = android(&service.list().await);
    assert!(!ids.iter().any(|id| id.starts_with("avd:")), "{ids:?}");
    fake.unset("fail-avds");

    // And for Devices turned off and on again.
    service.list().await;
    service.set_settings(Some(false), None).unwrap();
    assert!(service.list().await.devices.is_empty());
    service.set_settings(Some(true), None).unwrap();
    fake.set("fail-devices", "");
    fake.set("fail-avds", "");
    let listing = service.list().await;
    assert!(listing.devices.is_empty(), "{:?}", listing.devices);
    assert_eq!(listing.problems.len(), 2, "{:?}", listing.problems);
}

fn provider(fake: &Fake, data: &Path, agent_tools: bool) -> (DeviceToolsProvider, HostId) {
    let host = HostId::new("host-a");
    let service = fake.service(data, true);
    service.set_settings(None, Some(agent_tools)).unwrap();
    let settings = Arc::new(AgentToolSettingsStore::open(data, host.clone()));
    (
        DeviceToolsProvider::new(service, settings, host.clone()),
        host,
    )
}

fn thread_scope(host: &HostId) -> McpScope {
    McpScope::harness(
        HarnessKind::ClaudeCode,
        host.clone(),
        Some(ThreadId::new("thread-1")),
    )
}

#[tokio::test]
async fn agent_tools_need_their_switch_a_thread_and_this_computer() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let (off, host) = provider(&fake, data.path(), false);
    assert!(off.list_tools(&thread_scope(&host)).await.is_empty());

    let data = tempfile::tempdir().unwrap();
    let (on, host) = provider(&fake, data.path(), true);
    let names: Vec<_> = on
        .list_tools(&thread_scope(&host))
        .await
        .into_iter()
        .map(|tool| tool.name)
        .collect();
    assert_eq!(names, tools::TOOL_NAMES);

    // Another computer's session, or one without a thread, sees nothing and
    // is refused.
    let elsewhere = thread_scope(&HostId::new("host-b"));
    assert!(on.list_tools(&elsewhere).await.is_empty());
    let no_thread = McpScope::harness(HarnessKind::ClaudeCode, host.clone(), None);
    assert!(on.list_tools(&no_thread).await.is_empty());
    let context = ToolCallContext::new(elsewhere, "rein", Duration::from_secs(5));
    let refused = on
        .call_tool("device_list", serde_json::json!({}), &context)
        .await;
    assert!(refused.is_err());
    assert!(
        fake.calls()
            .iter()
            .all(|call| call != &vec!["devices", "-l"]),
        "a refused call ran nothing"
    );
}

#[tokio::test]
async fn an_agent_taps_in_the_pixels_of_its_screenshot() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let (provider, host) = provider(&fake, data.path(), true);
    let context = ToolCallContext::new(thread_scope(&host), "rein", Duration::from_secs(5));

    let early = provider
        .call_tool(
            "device_tap",
            serde_json::json!({"device_id": "emulator-5554", "x": 1, "y": 1}),
            &context,
        )
        .await;
    assert!(
        early.is_err(),
        "a tap needs a screenshot to measure against"
    );

    let shot = provider
        .call_tool(
            "device_screenshot",
            serde_json::json!({"device_id": "emulator-5554"}),
            &context,
        )
        .await
        .unwrap();
    assert!(matches!(
        shot.content[0],
        rein_mcp::types::Content::Image { .. }
    ));
    assert!(shot.text_output().contains("100×200"));

    provider
        .call_tool(
            "device_tap",
            serde_json::json!({"device_id": "emulator-5554", "x": 99, "y": 0}),
            &context,
        )
        .await
        .unwrap();
    let calls = fake.calls();
    assert_eq!(
        calls.last().unwrap(),
        &vec!["-s", "emulator-5554", "shell", "input", "tap", "99", "0"]
    );
    let outside = provider
        .call_tool(
            "device_tap",
            serde_json::json!({"device_id": "emulator-5554", "x": 500, "y": 0}),
            &context,
        )
        .await;
    assert!(outside.is_err());
}

#[tokio::test]
async fn an_agent_presses_keys_by_name() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let (provider, host) = provider(&fake, data.path(), true);
    let context = ToolCallContext::new(thread_scope(&host), "rein", Duration::from_secs(5));
    let press = |key: &str| {
        provider.call_tool(
            "device_press",
            serde_json::json!({"device_id": "emulator-5554", "key": key}),
            &context,
        )
    };
    press("back").await.unwrap();
    press("home").await.unwrap();
    assert_eq!(
        fake.inputs(),
        vec![
            vec!["input", "keyevent", "KEYCODE_BACK"],
            vec!["input", "keyevent", "KEYCODE_HOME"],
        ]
    );
    assert!(press("power").await.is_err());
    assert_eq!(fake.inputs().len(), 2, "an unknown key sent nothing");
}

#[tokio::test]
async fn an_agent_starts_an_emulator_and_gets_the_id_it_runs_under() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let (provider, host) = provider(&fake, data.path(), true);
    let context = ToolCallContext::new(thread_scope(&host), "rein", Duration::from_secs(5));
    let start = |id: &str| {
        provider.call_tool(
            "device_start",
            serde_json::json!({"device_id": id}),
            &context,
        )
    };
    let launches = || {
        fake.calls()
            .iter()
            .filter(|call| call.iter().any(|arg| arg == "-avd"))
            .count()
    };

    // One that runs already is answered, not started again.
    let running = start("avd:Pixel_8_API_35").await.unwrap();
    assert!(running.text_output().contains("emulator-5554"));
    assert_eq!(launches(), 0);

    // One that is off starts once, and the call ends when it has booted.
    let (started, ()) = tokio::join!(start("avd:Tablet_34"), async {
        eventually(|| launches() == 1).await;
        fake.set("avd-name", "Tablet_34");
    });
    assert!(started.unwrap().text_output().contains("emulator-5554"));
    assert_eq!(launches(), 1);

    // A phone is not rein's to start, and neither is an AVD nobody made.
    assert!(start("R58M123ABC").await.is_err());
    assert!(start("avd:Nope").await.is_err());
}

#[tokio::test]
async fn the_switches_and_the_pairing_registry_keep_to_their_own_files() {
    use crate::remote::registry::DeviceRegistry;
    use rein_protocol::PairScope;

    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let config = crate::config::Config::with_data_dir(data.path());
    let key = [7u8; 32];

    // A phone pairs directly, then both switches are turned on.
    let registry = DeviceRegistry::open(config.devices_path());
    registry
        .insert_direct(key, vec![PairScope::View, PairScope::Terminal])
        .unwrap();
    let service = fake.service(data.path(), true);
    service.set_settings(None, Some(true)).unwrap();
    // A later registry write must not undo the switches either.
    registry
        .insert_direct([8u8; 32], vec![PairScope::View])
        .unwrap();
    drop(registry);
    drop(service);

    // After a restart both are still there.
    let registry = DeviceRegistry::open(config.devices_path());
    assert_eq!(
        registry.scopes_for_key(&key),
        Some(vec![PairScope::View, PairScope::Terminal]),
        "the pairing survives the switches"
    );
    let service = fake.service(data.path(), false);
    assert_eq!(
        service.settings(),
        DeviceSettings {
            enabled: true,
            agent_tools: true
        },
        "the switches survive the registry"
    );
}

// One thread, so a forwarder that is not held back runs to its send at
// the first yield: nothing here depends on how tasks happen to be scheduled.
#[tokio::test(flavor = "current_thread")]
async fn a_viewer_joining_a_live_loop_gets_its_reply_before_its_first_still() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let (tx, mut rx) = mpsc::channel(16);
    let first = ConnectionDevices::new(tx);
    watch_on(&first, &service, &mut rx).await;
    still(next_outbound(&mut rx).await);

    // The loop holds a still. A second viewer's watch starts, and its reply
    // is held back: however long it waits, no still on its stream goes out.
    let (tx2, mut rx2) = mpsc::channel(16);
    let second = ConnectionDevices::new(tx2.clone());
    let subscription = service.watch(EMULATOR).await.unwrap();
    let (stream_id, gate) = second.start(subscription).unwrap();
    for _ in 0..50 {
        tokio::task::yield_now().await;
    }
    assert!(
        rx2.try_recv().is_err(),
        "a still went out before the reply that names its stream"
    );
    // The reply goes, then the gate opens, and the still follows it.
    tx2.send(Outbound::Text(format!("reply {stream_id}")))
        .await
        .unwrap();
    gate.open();
    assert!(
        matches!(next_outbound(&mut rx2).await, Outbound::Text(text) if text == format!("reply {stream_id}"))
    );
    assert_eq!(still(next_outbound(&mut rx2).await).stream_id, stream_id);

    // The same through `open`, on another connection and on the first.
    let (tx3, mut rx3) = mpsc::channel(16);
    let third = ConnectionDevices::new(tx3);
    let id = watch_on(&third, &service, &mut rx3).await;
    assert_eq!(still(next_outbound(&mut rx3).await).stream_id, id);
    let again = watch_on(&first, &service, &mut rx).await;
    assert_eq!(still(next_outbound(&mut rx).await).stream_id, again);
    assert_eq!(service.active_streams(), 1);
}

#[tokio::test]
async fn a_watch_the_client_never_claims_ends_and_frees_the_device() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    // The client's request timed out before the reply came: it never draws
    // a still and never unwatches.
    let (tx, mut rx) = mpsc::channel(16);
    let conn = ConnectionDevices::new(tx).with_unclaimed_after(Duration::from_millis(200));
    let stream_id = watch_on(&conn, &service, &mut rx).await;
    still(next_outbound(&mut rx).await);
    let ended = loop {
        match next_outbound(&mut rx).await {
            Outbound::Text(text) => break serde_json::from_str::<ServerFrame>(&text).unwrap(),
            Outbound::Binary(_) | Outbound::TunnelAck(_) | Outbound::Bulk(_) => continue,
        }
    };
    assert!(matches!(
        ended,
        ServerFrame::DeviceStreamEnded { stream_id: id, reason: DeviceStreamEnd::Failed { .. } } if id == stream_id
    ));
    eventually(|| conn.open_count() == 0).await;
    eventually(|| service.active_streams() == 0).await;

    // One that draws its still is kept.
    let (tx, mut rx) = mpsc::channel(16);
    let conn = ConnectionDevices::new(tx).with_unclaimed_after(Duration::from_millis(200));
    let stream_id = watch_on(&conn, &service, &mut rx).await;
    let seq = still(next_outbound(&mut rx).await).seq;
    conn.ack(stream_id, seq);
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert_eq!(conn.open_count(), 1);
}

#[tokio::test]
async fn credit_for_a_still_not_sent_is_ignored() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let (tx, mut rx) = mpsc::channel(16);
    let conn = ConnectionDevices::new(tx);
    let stream_id = watch_on(&conn, &service, &mut rx).await;
    assert_eq!(still(next_outbound(&mut rx).await).seq, 1);
    // Credit far past what was sent, before anything else was.
    conn.ack(stream_id, 1_000);
    fake.screen([200, 0, 0, 255]);
    assert_eq!(still(next_outbound(&mut rx).await).seq, 2);
    // Two in flight, none drawn: the window holds whatever was claimed.
    fake.screen([0, 200, 0, 255]);
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert!(
        rx.try_recv().is_err(),
        "future credit let a third still through"
    );
    conn.ack(stream_id, 2);
    assert_eq!(still(next_outbound(&mut rx).await).seq, 3);
}

#[tokio::test]
async fn nothing_is_captured_while_every_watcher_is_full() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let (tx, mut rx) = mpsc::channel(16);
    let conn = ConnectionDevices::new(tx);
    watch_on(&conn, &service, &mut rx).await;
    still(next_outbound(&mut rx).await);
    fake.screen([200, 0, 0, 255]);
    still(next_outbound(&mut rx).await);
    // A third, different screen fills the window, and the watcher draws
    // nothing.
    fake.screen([0, 200, 0, 255]);
    tokio::time::sleep(Duration::from_millis(200)).await;
    let before = fake.captures();
    tokio::time::sleep(Duration::from_millis(400)).await;
    assert!(
        fake.captures() <= before + 1,
        "captured {} more for a watcher with no room",
        fake.captures() - before
    );
}

#[tokio::test]
async fn inputs_run_one_at_a_time_in_the_order_they_arrived() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    // Learn the screen size first, so input runs only `input` calls.
    service
        .input(
            EMULATOR,
            DeviceInput::Tap { x: 0.0, y: 0.0 },
            InputOrigin::Person,
        )
        .await
        .unwrap();
    let before = fake.inputs().len();
    // Typing, more typing and Enter arrive back to back, the way the Device
    // tab sends them. Nobody waits on the typing: only Enter is awaited, so
    // the typing runs first only because it arrived first.
    fake.hold("input-text");
    let hello = service.input(
        EMULATOR,
        DeviceInput::Text {
            text: "hello".into(),
        },
        InputOrigin::Person,
    );
    let world = service.input(
        EMULATOR,
        DeviceInput::Text {
            text: "world".into(),
        },
        InputOrigin::Person,
    );
    let enter = tokio::spawn(service.input(
        EMULATOR,
        DeviceInput::Key {
            key: DeviceKey::Enter,
        },
        InputOrigin::Person,
    ));
    // The first text is held in adb; nothing after it has started.
    fake.held("input-text").await;
    let started: Vec<_> = fake.inputs()[before..].to_vec();
    assert_eq!(
        started,
        vec![vec!["input", "text", "hello"]],
        "only the first input started"
    );
    assert!(!enter.is_finished());
    fake.release("input-text");
    enter.await.unwrap().unwrap();
    hello.await.unwrap();
    world.await.unwrap();
    let finished: Vec<_> = fake
        .finished()
        .into_iter()
        .filter(|call| call.contains(" input ") && !call.contains(" tap "))
        .collect();
    assert_eq!(
        finished,
        vec![
            "-s emulator-5554 shell input text hello",
            "-s emulator-5554 shell input text world",
            "-s emulator-5554 shell input keyevent KEYCODE_ENTER",
        ]
    );
}

#[tokio::test]
async fn turning_a_switch_off_stops_the_rest_of_an_input() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    service
        .input(
            EMULATOR,
            DeviceInput::Tap { x: 0.0, y: 0.0 },
            InputOrigin::Person,
        )
        .await
        .unwrap();
    fake.slow_input("0.3");
    let before = fake.inputs().len();

    // Three lines are five commands; Devices goes off during the first.
    let typing = tokio::spawn(service.input(
        EMULATOR,
        DeviceInput::Text {
            text: "one\ntwo\nthree".into(),
        },
        InputOrigin::Person,
    ));
    let queued = tokio::spawn(service.input(
        EMULATOR,
        DeviceInput::Key {
            key: DeviceKey::Enter,
        },
        InputOrigin::Person,
    ));
    eventually(|| fake.inputs().len() == before + 1).await;
    service.set_settings(Some(false), None).unwrap();
    assert!(typing.await.unwrap().is_err());
    assert!(queued.await.unwrap().is_err(), "queued work stops too");
    assert_eq!(fake.inputs().len(), before + 1, "{:?}", fake.inputs());

    // An agent's input stops when agent access goes off.
    service.set_settings(Some(true), Some(true)).unwrap();
    let before = fake.inputs().len();
    let agent = tokio::spawn(service.input(
        EMULATOR,
        DeviceInput::Text {
            text: "a\nb".into(),
        },
        InputOrigin::Agent,
    ));
    eventually(|| fake.inputs().len() == before + 1).await;
    service.set_settings(None, Some(false)).unwrap();
    assert!(agent.await.unwrap().is_err());
    assert_eq!(fake.inputs().len(), before + 1);
}

#[tokio::test]
async fn input_does_not_push_captures_past_four_a_second() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service_at(data.path(), true, Timing::default().interval);
    let (tx, mut rx) = mpsc::channel(64);
    let conn = ConnectionDevices::new(tx);
    let stream_id = watch_on(&conn, &service, &mut rx).await;
    still(next_outbound(&mut rx).await);
    // Keep the window open so nothing is skipped for want of room.
    let drain = tokio::spawn(async move {
        while let Some(outbound) = rx.recv().await {
            if let Outbound::Binary(bytes) = outbound {
                let frame = BinaryFrame::decode(&bytes).unwrap();
                conn.ack(stream_id, frame.seq);
            }
        }
    });
    let before = fake.captures();
    let started = std::time::Instant::now();
    let mut taps = 0;
    while started.elapsed() < Duration::from_millis(1500) {
        service
            .input(
                EMULATOR,
                DeviceInput::Tap { x: 0.5, y: 0.5 },
                InputOrigin::Person,
            )
            .await
            .unwrap();
        taps += 1;
    }
    let captures = fake.captures() - before;
    let seconds = started.elapsed().as_secs_f64();
    assert!(taps > 10, "the fake is fast: {taps} taps");
    assert!(
        (captures as f64) <= 4.0 * seconds + 1.0,
        "{captures} captures in {seconds:.2} s"
    );
    drain.abort();
}

#[tokio::test]
async fn rotate_is_for_emulators_and_leaves_a_phone_alone() {
    let fake = Fake::new();
    std::fs::write(
        fake.dir.path().join("devices.txt"),
        "List of devices attached\nR58M123ABC             device usb:1-1 model:SM_S918B transport_id:2\n",
    )
    .unwrap();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let refused = service
        .input("R58M123ABC", DeviceInput::Rotate, InputOrigin::Person)
        .await;
    assert!(refused.is_err());
    assert!(
        fake.calls()
            .iter()
            .all(|call| !call.iter().any(|arg| arg == "settings")),
        "nothing changed the phone's settings: {:?}",
        fake.calls()
    );
}

#[tokio::test]
async fn a_device_the_raw_reader_refuses_gets_a_png_from_then_on() {
    let fake = Fake::new();
    // RGB_565 (format 4), which the raw reader does not take.
    let mut raw = raw_screencap(100, 200, [0, 0, 0, 255]);
    raw[8] = 4;
    std::fs::write(fake.dir.path().join("screen.raw"), raw).unwrap();
    let png = image::RgbImage::from_pixel(100, 200, image::Rgb([10, 20, 30]));
    png.save(fake.dir.path().join("screen.png")).unwrap();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), true);
    let (tx, mut rx) = mpsc::channel(16);
    let conn = ConnectionDevices::new(tx);
    watch_on(&conn, &service, &mut rx).await;
    still(next_outbound(&mut rx).await);
    eventually(|| fake.captures() >= 6).await;
    let raw_calls = fake
        .calls()
        .iter()
        .filter(|call| call.last().map(String::as_str) == Some("screencap"))
        .count();
    assert_eq!(raw_calls, 1, "the raw screenshot was tried once");
}

#[tokio::test]
async fn an_agent_taps_against_its_own_threads_screenshot() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let (provider, host) = provider(&fake, data.path(), true);
    let mine = ToolCallContext::new(thread_scope(&host), "rein", Duration::from_secs(5));
    let theirs = ToolCallContext::new(
        McpScope::harness(
            HarnessKind::ClaudeCode,
            host.clone(),
            Some(ThreadId::new("thread-2")),
        ),
        "rein",
        Duration::from_secs(5),
    );
    provider
        .call_tool(
            "device_screenshot",
            serde_json::json!({"device_id": EMULATOR}),
            &mine,
        )
        .await
        .unwrap();
    let blind = provider
        .call_tool(
            "device_tap",
            serde_json::json!({"device_id": EMULATOR, "x": 1, "y": 1}),
            &theirs,
        )
        .await;
    assert!(
        blind.is_err(),
        "another thread's screenshot says nothing about this agent's"
    );
}

/// A service whose device list is cold, so the next lookup lists first.
fn cold(fake: &Fake, data: &Path, agent_tools: bool) -> Arc<DeviceService> {
    let service = fake.service(data, true);
    service.set_settings(None, Some(agent_tools)).unwrap();
    service
}

#[tokio::test]
async fn a_switch_turned_off_during_discovery_stops_what_waited_on_it() {
    let fake = Fake::new();
    let ran = |fake: &Fake, word: &str| fake.calls().iter().any(|c| c.iter().any(|a| a == word));

    // An agent's screenshot on a cold list; agent access goes while adb lists.
    let data = tempfile::tempdir().unwrap();
    let service = cold(&fake, data.path(), true);
    fake.hold("devices");
    let shot = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.screenshot(EMULATOR).await }
    });
    fake.held("devices").await;
    service.set_settings(None, Some(false)).unwrap();
    fake.release("devices");
    assert!(
        shot.await.unwrap().is_err(),
        "no image for an agent without access"
    );
    assert!(!ran(&fake, "screencap"), "nothing was captured");

    // Stop, with Devices turned off while adb lists.
    let data = tempfile::tempdir().unwrap();
    let service = cold(&fake, data.path(), false);
    std::fs::remove_file(fake.dir.path().join("held-devices")).unwrap();
    fake.hold("devices");
    let stop = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.stop(EMULATOR, InputOrigin::Person).await }
    });
    fake.held("devices").await;
    service.set_settings(Some(false), None).unwrap();
    fake.release("devices");
    assert!(stop.await.unwrap().is_err());
    assert!(!ran(&fake, "kill"), "the emulator was not stopped");

    // Starting an AVD, with Devices turned off while the emulator lists them.
    let data = tempfile::tempdir().unwrap();
    let service = cold(&fake, data.path(), false);
    fake.hold("list-avds");
    let start = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.start("avd:Tablet_34", InputOrigin::Person).await }
    });
    fake.held("list-avds").await;
    service.set_settings(Some(false), None).unwrap();
    fake.release("list-avds");
    assert!(start.await.unwrap().is_err(), "the AVD was not launched");

    // A listing that Devices went off under runs nothing more and is empty.
    let data = tempfile::tempdir().unwrap();
    let service = cold(&fake, data.path(), false);
    let before = fake.calls().len();
    std::fs::remove_file(fake.dir.path().join("held-devices")).unwrap();
    fake.hold("devices");
    let listing = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.list().await }
    });
    fake.held("devices").await;
    service.set_settings(Some(false), None).unwrap();
    fake.release("devices");
    let listing = listing.await.unwrap();
    assert!(listing.devices.is_empty());
    assert_eq!(
        fake.calls().len(),
        before + 1,
        "only the held call ran: {:?}",
        &fake.calls()[before..]
    );
}

#[tokio::test]
async fn an_agent_screenshot_taken_as_access_ends_is_withheld() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = cold(&fake, data.path(), true);
    service.list().await;

    // Access goes while the screenshot is in adb: the image is not returned.
    fake.hold("screencap");
    let shot = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.screenshot(EMULATOR).await }
    });
    fake.held("screencap").await;
    service.set_settings(None, Some(false)).unwrap();
    fake.release("screencap");
    assert!(shot.await.unwrap().is_err(), "the still was withheld");

    // A raw screenshot the reader refuses is not retried as a PNG once
    // access has gone.
    let mut raw = raw_screencap(100, 200, [0, 0, 0, 255]);
    raw[8] = 4;
    std::fs::write(fake.dir.path().join("screen.raw"), raw).unwrap();
    let png = image::RgbImage::from_pixel(100, 200, image::Rgb([10, 20, 30]));
    png.save(fake.dir.path().join("screen.png")).unwrap();
    service.set_settings(None, Some(true)).unwrap();
    std::fs::remove_file(fake.dir.path().join("held-screencap")).unwrap();
    fake.hold("screencap");
    let shot = tokio::spawn({
        let service = Arc::clone(&service);
        async move { service.screenshot(EMULATOR).await }
    });
    fake.held("screencap").await;
    service.set_settings(None, Some(false)).unwrap();
    fake.release("screencap");
    assert!(shot.await.unwrap().is_err());
    assert!(
        fake.calls()
            .iter()
            .all(|call| call.last().map(String::as_str) != Some("-p")),
        "no PNG retry: {:?}",
        fake.calls()
    );
}

#[tokio::test]
async fn the_settings_carry_a_revision_that_grows_with_each_change() {
    let fake = Fake::new();
    let data = tempfile::tempdir().unwrap();
    let service = fake.service(data.path(), false);
    let mut changes = service.subscribe();
    let (_, first) = service.versioned();
    let (_, saved) = service.set_settings(Some(true), None).unwrap();
    assert!(saved > first);
    assert_eq!(changes.recv().await.unwrap().1, saved);
    let (settings, now) = service.set_settings(None, Some(true)).unwrap();
    assert!(now > saved);
    assert_eq!(service.versioned(), (settings, now));
}
