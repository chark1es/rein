//! The device hub against a fake `adb` and `emulator` on `PATH` (ADR-153).
//!
//! The fakes are shell scripts that write each call's arguments, one per
//! line after a `---` line, to a log, and answer like the real tools from
//! files the test controls. Unix only: they are `sh` scripts.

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
case "$*" in
  "devices -l") cat '{devices}' ;;
  *" shell getprop") printf '[ro.build.version.release]: [15]\n[sys.boot_completed]: [1]\n[ro.product.model]: [sdk_gphone64]\n' ;;
  *" emu avd name") printf 'Pixel_8_API_35\r\nOK\r\n' ;;
  *" exec-out screencap") cat '{screen}' ;;
  *" settings get system user_rotation") printf '0\n' ;;
esac
"#,
                log = log.display(),
                devices = devices.display(),
                screen = screen.display(),
            ),
        );
        fake.script(
            "sdk/emulator/emulator",
            &format!(
                r#"#!/bin/sh
printf '%s\n' --- emulator "$@" >> '{log}'
case "$*" in
  "-list-avds") printf 'INFO    | Storing crashdata in: /tmp/x\nPixel_8_API_35\nTablet_34\n' ;;
esac
"#,
                log = log.display()
            ),
        );
        fake.screen([10, 20, 30, 255]);
        fake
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

    fn service(&self, data: &Path, enabled: bool) -> Arc<DeviceService> {
        let service = DeviceService::new(
            data,
            self.env(),
            Timing {
                interval: Duration::from_millis(20),
            },
        );
        if enabled {
            service.set_settings(Some(true), None).unwrap();
        }
        service
    }
}

async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..200 {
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

fn still(outbound: Outbound) -> BinaryFrame {
    match outbound {
        Outbound::Binary(bytes) => {
            let frame = BinaryFrame::decode(&bytes).unwrap();
            assert_eq!(frame.kind, BinaryKind::DeviceFrame);
            assert_eq!(&frame.payload[..2], &[0xff, 0xd8], "a JPEG");
            frame
        }
        Outbound::Text(text) => panic!("expected a still, got {text}"),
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
                &DeviceInput::Key {
                    key: DeviceKey::Home
                }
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
        !changes.try_recv().unwrap().enabled,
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
        .input("emulator-5554", &DeviceInput::Tap { x: 0.5, y: 0.5 })
        .await
        .unwrap();
    service
        .input(
            "emulator-5554",
            &DeviceInput::Text {
                text: "a b;reboot".into(),
            },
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
        .input("emulator-5554", &DeviceInput::Rotate)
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
                    &DeviceInput::Key {
                        key: DeviceKey::Back
                    }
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
    let stream_id = conn
        .start(service.watch("emulator-5554").await.unwrap())
        .unwrap();
    let frame = still(next_outbound(&mut rx).await);
    assert_eq!(frame.stream_id, stream_id);
    assert_eq!(frame.seq, 1);
    assert_eq!(service.active_streams(), 1);

    // A second connection shares the same capture loop.
    let (tx2, mut rx2) = mpsc::channel(16);
    let other = ConnectionDevices::new(tx2);
    other
        .start(service.watch("emulator-5554").await.unwrap())
        .unwrap();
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
    let stream_id = conn
        .start(service.watch("emulator-5554").await.unwrap())
        .unwrap();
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

    // Drawing them lets the newest through, not each one it missed.
    conn.ack(stream_id, 2);
    let next = still(next_outbound(&mut rx).await);
    assert_eq!(next.seq, 3);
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
    let stream_id = conn
        .start(service.watch("emulator-5554").await.unwrap())
        .unwrap();
    still(next_outbound(&mut rx).await);
    service.set_settings(Some(false), None).unwrap();
    let ended = loop {
        match next_outbound(&mut rx).await {
            Outbound::Text(text) => break serde_json::from_str::<ServerFrame>(&text).unwrap(),
            Outbound::Binary(_) => continue,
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
    conn.start(service.watch("emulator-5554").await.unwrap())
        .unwrap();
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
            Outbound::Binary(_) => continue,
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
