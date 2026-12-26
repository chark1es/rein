//! The device providers against a fake Expo API and a fake Simlock (ADR-153).
//!
//! Each fake is one HTTP server whose answers come from state the test can
//! read and change. Nothing here reaches a real service.

use std::io::Cursor;

use base64::Engine;
use rein_protocol::{DeviceKey, DevicePlatform, DeviceState, ThreadId};
use serde_json::{Value, json};
use wiremock::matchers::any;
use wiremock::{Mock, MockServer, Request, ResponseTemplate};

use super::*;
use crate::devices::agent_cli::{Bind, Launcher};
use crate::devices::hosts::{Exec, Reach};
use crate::devices::toolchain::{ToolEnv, Toolchain};
use crate::devices::{DeviceService, DeviceSettings, OpenOutcome, Timing};

const APP: &str = "a415eac6-231a-4b38-b481-3255a59f13b8";
const TOKEN: &str = "expo-secret-token";
const POLL: Duration = Duration::from_millis(20);

fn picture(format: image::ImageFormat) -> Vec<u8> {
    let mut bytes = Cursor::new(Vec::new());
    DynamicImage::new_rgb8(40, 80)
        .write_to(&mut bytes, format)
        .unwrap();
    bytes.into_inner()
}

async fn eventually(mut check: impl FnMut() -> bool) {
    for _ in 0..500 {
        if check() {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("the condition never held");
}

/// One request a fake got.
#[derive(Clone, Debug)]
struct Got {
    line: String,
    body: Value,
}

#[derive(Default)]
struct State {
    got: Vec<Got>,
    /// Expo: `(id, name, platform, status)`.
    sessions: Vec<(String, String, String, String)>,
    /// Expo: what creating a session answers instead of 200. With 500 the
    /// session is made all the same.
    create: Option<u16>,
    /// The status a new session has.
    fresh: &'static str,
    /// Expo: what stopping a session answers instead of ending it. With 200
    /// the stop is accepted and the session goes on.
    stop: Option<u16>,
    /// Expo: the access token was revoked.
    revoked: bool,
    /// Expo: the requests it refuses with 403, whatever the token.
    refuse: Vec<&'static str>,
    /// Expo: how long reading one session takes to answer.
    slow_read: Duration,
    /// Expo: how long a tap takes to answer.
    slow_tap: Duration,
    /// Simlock: whether the lease is held.
    leased: bool,
}

#[derive(Clone)]
struct Fake {
    state: Arc<Mutex<State>>,
    uri: String,
}

impl Fake {
    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state.lock().unwrap()
    }

    fn count(&self, line: &str) -> usize {
        self.state()
            .got
            .iter()
            .filter(|got| got.line == line)
            .count()
    }

    fn body(&self, line: &str) -> Value {
        let state = self.state();
        let got = state.got.iter().rfind(|got| got.line == line);
        got.unwrap_or_else(|| panic!("no {line}")).body.clone()
    }

    fn note(&self, request: &Request) -> String {
        let line = format!("{} {}", request.method, request.url.path());
        self.state().got.push(Got {
            line: line.clone(),
            body: serde_json::from_slice(&request.body).unwrap_or(Value::Null),
        });
        line
    }
}

/// Starts a server that answers with `answer`.
async fn serve(
    answer: impl Fn(&Fake, &str, &Request) -> ResponseTemplate + Send + Sync + 'static,
) -> (MockServer, Fake) {
    let server = MockServer::start().await;
    let fake = Fake {
        state: Arc::new(Mutex::new(State {
            fresh: "in-progress",
            ..State::default()
        })),
        uri: server.uri(),
    };
    let own = fake.clone();
    Mock::given(any())
        .respond_with(move |request: &Request| {
            let line = own.note(request);
            answer(&own, &line, request)
        })
        .mount(&server)
        .await;
    (server, fake)
}

fn bearer(request: &Request) -> &str {
    request
        .headers
        .get("authorization")
        .and_then(|value| value.to_str().ok())
        .unwrap_or_default()
}

fn ok(body: Value) -> ResponseTemplate {
    ResponseTemplate::new(200).set_body_json(body)
}

async fn expo() -> (MockServer, Fake) {
    serve(|fake, line, request| {
        const SESSIONS: &str = "/v2/device-run-sessions";
        let view = |fake: &Fake, session: &(String, String, String, String)| {
            json!({
                "id": session.0,
                "name": session.1,
                "platform": session.2,
                "status": session.3,
                "deviceIdentifier": if session.2 == "ios" { "iPhone 17" } else { "medium_phone" },
                "errors": [],
                "remoteConfig": (session.3 == "in-progress").then(|| json!({
                    "agentDeviceRemoteSessionUrl": "https://controller.example.com",
                    "agentDeviceRemoteSessionToken": "controller-token",
                    "previewApiUrl": format!("{}/", fake.uri),
                    "webPreviewToken": "preview-token",
                })),
            })
        };
        let path = request.url.path();
        if path.starts_with(SESSIONS) {
            if fake.state().revoked || bearer(request) != format!("Bearer {TOKEN}") {
                return ResponseTemplate::new(401);
            }
        } else if bearer(request) != "Bearer preview-token" {
            return ResponseTemplate::new(401);
        }
        let mut state = fake.state();
        if state.refuse.contains(&line) {
            return ResponseTemplate::new(403);
        }
        if line == format!("POST {SESSIONS}") {
            let body: Value = serde_json::from_slice(&request.body).unwrap();
            if state.create == Some(400) {
                return ResponseTemplate::new(400).set_body_json(
                    json!({"errors": [{"code": "VALIDATION", "message": "Not enabled"}]}),
                );
            }
            let session = (
                format!("session-{}", state.sessions.len() + 1),
                body["name"].as_str().unwrap().to_owned(),
                body["platform"].as_str().unwrap().to_owned(),
                state.fresh.to_owned(),
            );
            state.sessions.push(session.clone());
            if state.create == Some(500) {
                return ResponseTemplate::new(500);
            }
            return ok(json!({"data": view(fake, &session)}));
        }
        if line == format!("GET {SESSIONS}") {
            let sessions: Vec<_> = state.sessions.iter().map(|one| view(fake, one)).collect();
            return ok(json!({"data": {"sessions": sessions, "nextCursor": null}}));
        }
        if let Some(rest) = path.strip_prefix(&format!("{SESSIONS}/")) {
            let (id, stop) = match rest.strip_suffix("/stop") {
                Some(id) => (id, true),
                None => (rest, false),
            };
            let state = &mut *state;
            let Some(session) = state.sessions.iter_mut().find(|one| one.0 == id) else {
                return ResponseTemplate::new(404);
            };
            match state.stop.filter(|_| stop) {
                Some(200) => {}
                Some(status) => return ResponseTemplate::new(status),
                None if stop => session.3 = "stopped".into(),
                None => {}
            }
            let slow = if stop {
                Duration::ZERO
            } else {
                state.slow_read
            };
            return ok(json!({"data": view(fake, session)})).set_delay(slow);
        }
        match line {
            "GET /api" => ok(json!({"device": "UDID-1"})),
            "GET /helper/UDID-1/stream.mjpeg" => {
                let jpeg = picture(image::ImageFormat::Jpeg);
                let mut body = format!(
                    "--frame\r\nContent-Type: image/jpeg\r\nContent-Length: {}\r\n\r\n",
                    jpeg.len()
                )
                .into_bytes();
                body.extend(jpeg);
                body.extend(b"\r\n");
                ResponseTemplate::new(200)
                    .set_body_raw(body, "multipart/x-mixed-replace; boundary=frame")
            }
            "POST /vendor/serve-emu/api/screenshot" => ResponseTemplate::new(200)
                .set_body_raw(picture(image::ImageFormat::Png), "image/png"),
            "POST /vendor/serve-emu/api/tap" => ok(json!({"ok": true})).set_delay(state.slow_tap),
            _ => ResponseTemplate::new(404),
        }
    })
    .await
}

fn eas_setup(agents_may_start: bool) -> DeviceProviderSetup {
    DeviceProviderSetup::Eas {
        app_id: APP.into(),
        max_minutes: 30,
        idle_minutes: 5,
        max_sessions: 1,
        agents_may_start,
    }
}

fn service(data: &Path, expo: &str, enabled: bool) -> Arc<DeviceService> {
    service_with_path(data, expo, enabled, None)
}

fn service_with_path(
    data: &Path,
    expo: &str,
    enabled: bool,
    path: Option<std::ffi::OsString>,
) -> Arc<DeviceService> {
    let env = ToolEnv {
        os: "linux",
        path,
        ..ToolEnv::default()
    };
    let timing = Timing {
        interval: Duration::from_millis(20),
        boot_poll: Duration::from_millis(20),
    };
    let providers = Providers::open_with(data, enabled, Url::parse(expo).unwrap(), POLL);
    let switches = DeviceSettings {
        enabled,
        agent_tools: true,
    };
    DeviceService::with_providers(data, env, timing, switches, Vec::new(), providers)
}

fn add_eas(service: &Arc<DeviceService>, agents_may_start: bool) -> String {
    service
        .save_provider(None, "Expo", eas_setup(agents_may_start), Some(TOKEN))
        .unwrap();
    service.provider_entries()[0].provider.id.clone()
}

async fn state_of(service: &Arc<DeviceService>, id: &str) -> Option<DeviceState> {
    let listing = service.list().await;
    let device = listing.devices.into_iter().find(|device| device.id == id);
    device.map(|device| device.state)
}

async fn wait_for(service: &Arc<DeviceService>, id: &str, state: DeviceState) {
    for _ in 0..500 {
        if state_of(service, id).await == Some(state) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{id} never was {state:?}");
}

#[tokio::test]
async fn an_expo_session_starts_only_once_its_cost_is_agreed_to() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, false);
    let id = format!("{provider}/ios-1");

    // Listing asks nothing of Expo and says what starting one means.
    let listing = service.list().await;
    let ids: Vec<_> = listing.devices.iter().map(|d| d.id.clone()).collect();
    assert_eq!(ids, [format!("{provider}/android-1"), id.clone()]);
    let lease = listing.devices[1].lease.unwrap();
    assert!(lease.billed);
    assert_eq!((lease.max_minutes, lease.idle_minutes), (30, Some(5)));
    assert!(fake.state().got.is_empty());

    assert!(service.start(&id, InputOrigin::Person).await.is_err());
    assert!(service.start(&id, InputOrigin::Agent).await.is_err());
    // Agreed to a shorter limit than it has now.
    let shorter = service.start_approved(&id, InputOrigin::Person, Some(10));
    assert!(shorter.await.is_err());
    assert!(fake.state().got.is_empty(), "nothing was asked for yet");

    service
        .start_approved(&id, InputOrigin::Person, Some(30))
        .await
        .unwrap();
    let body = fake.body("POST /v2/device-run-sessions");
    assert_eq!(body["appId"], APP);
    assert_eq!(body["platform"], "ios");
    assert_eq!(body["type"], "agent-device");
    assert_eq!(body["maxDurationMinutes"], 30);
    assert_eq!(body["maxIdleTimeMinutes"], 5);
    wait_for(&service, &id, DeviceState::Running).await;
    // One is the limit, so no other is offered.
    let listing = service.list().await;
    assert_eq!(listing.devices.len(), 1);
    assert_eq!(listing.devices[0].name, "iPhone 17 (Expo)");

    let still = service.screenshot(&id).await.unwrap();
    assert_eq!((still.screen_width, still.screen_height), (40, 80));
    assert_eq!(
        fake.count("POST /vendor/serve-emu/api/screenshot"),
        0,
        "a Simulator's stills are not kept at Expo"
    );

    service.stop(&id, InputOrigin::Person).await.unwrap();
    assert_eq!(fake.state().sessions[0].3, "stopped");
    assert_eq!(state_of(&service, &id).await, Some(DeviceState::Off));
    let ledger = data.path().join(format!("device/eas/{provider}.json"));
    // No session is left to look after.
    eventually(|| !ledger.exists()).await;
}

#[tokio::test]
async fn an_expo_emulator_is_driven_through_its_preview() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let id = format!("{}/android-1", add_eas(&service, true));
    // The person allowed agents to start sessions.
    let opened = service
        .open(&ThreadId::new("t1"), &id, Duration::from_secs(5))
        .await
        .unwrap();
    let OpenOutcome::Open { device, .. } = opened else {
        panic!("it runs");
    };
    assert_eq!(device.platform, DevicePlatform::Android);
    service
        .input(
            &id,
            DeviceInput::Tap { x: 0.5, y: 0.25 },
            InputOrigin::Agent,
        )
        .await
        .unwrap();
    assert_eq!(
        fake.body("POST /vendor/serve-emu/api/tap"),
        json!({"x": 0.5, "y": 0.25})
    );
    service
        .close(&ThreadId::new("t1"), Some(&id), true)
        .await
        .unwrap();
    assert_eq!(fake.state().sessions[0].3, "stopped");
}

#[tokio::test]
async fn a_refused_session_leaves_nothing_behind() {
    let (_server, fake) = expo().await;
    fake.state().create = Some(400);
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let id = format!("{}/ios-1", add_eas(&service, false));
    let error = service
        .start_approved(&id, InputOrigin::Person, Some(30))
        .await
        .unwrap_err();
    assert!(error.message.contains("Not enabled"), "{}", error.message);
    assert_eq!(state_of(&service, &id).await, Some(DeviceState::Off));
}

#[tokio::test]
async fn a_session_whose_creation_got_no_answer_is_found_and_stopped() {
    let (_server, fake) = expo().await;
    fake.state().create = Some(500);
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let id = format!("{}/ios-1", add_eas(&service, false));
    let started = service.start_approved(&id, InputOrigin::Person, Some(30));
    assert!(started.await.is_err());
    eventually(|| fake.state().sessions[0].3 == "stopped").await;
    wait_for(&service, &id, DeviceState::Off).await;
    assert_eq!(fake.count("POST /v2/device-run-sessions"), 1);
}

#[tokio::test]
async fn a_restart_goes_on_with_its_sessions_and_stops_them_once_devices_is_off() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let first = service(data.path(), &fake.uri, true);
    let id = format!("{}/ios-1", add_eas(&first, false));
    first
        .start_approved(&id, InputOrigin::Person, Some(30))
        .await
        .unwrap();
    wait_for(&first, &id, DeviceState::Running).await;

    let second = service(data.path(), &fake.uri, true);
    wait_for(&second, &id, DeviceState::Running).await;
    assert_eq!(fake.count("POST /v2/device-run-sessions"), 1);

    let third = service(data.path(), &fake.uri, false);
    eventually(|| fake.state().sessions[0].3 == "stopped").await;
    assert!(third.list().await.devices.is_empty());
}

#[tokio::test]
async fn turning_devices_off_stops_what_is_billed() {
    let (_server, fake) = expo().await;
    // Still in Expo's queue.
    fake.state().fresh = "queued";
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let id = format!("{}/ios-1", add_eas(&service, false));
    service
        .start_approved(&id, InputOrigin::Person, Some(30))
        .await
        .unwrap();
    assert_eq!(state_of(&service, &id).await, Some(DeviceState::Booting));
    service.set_settings(Some(false), None).unwrap();
    eventually(|| fake.state().sessions[0].3 == "stopped").await;
}

fn sse(stdout: &[u8]) -> ResponseTemplate {
    let chunk = base64::engine::general_purpose::STANDARD.encode(stdout);
    let output = json!({"chunk": chunk, "stream": "stdout", "encoding": "base64"});
    ResponseTemplate::new(200).set_body_raw(
        format!("event: output\ndata: {output}\n\nevent: exit\ndata: {{\"exitCode\":0}}\n\n"),
        "text/event-stream",
    )
}

async fn pool() -> (MockServer, Fake) {
    serve(|fake, line, request| {
        if bearer(request) != "Bearer slk_agent" {
            return ResponseTemplate::new(401);
        }
        let mut state = fake.state();
        match line {
            "GET /v1/catalog" => ok(json!({"platforms": [
                {"platform": "android", "modelRuntimes": {"Pixel 9": ["36"]}},
                {"platform": "ios", "modelRuntimes": {"iPhone 17": ["27.0"]}}
            ]})),
            "POST /v1/lease-requests" => ResponseTemplate::new(201)
                .set_body_json(json!({"request": {"id": "req_1", "state": "queued"}})),
            "GET /v1/lease-requests/req_1" => {
                state.leased = true;
                ok(
                    json!({"request": {"id": "req_1", "state": "granted", "lease": {
                        "id": "lse_1",
                        "platform": "android",
                        "device": "Pixel 9",
                        "address": "emulator-5556",
                    }}}),
                )
            }
            "POST /v1/leases/lse_1/handovers" => ok(json!({"secret": "slh_lease"})),
            "DELETE /v1/leases/lse_1" => {
                state.leased = false;
                ResponseTemplate::new(202).set_body_json(json!({"released": true}))
            }
            "POST /v1/leases/lse_1/exec" => {
                let body: Value = serde_json::from_slice(&request.body).unwrap();
                let args = body["args"].as_array().unwrap();
                if args.iter().any(|arg| arg == "screencap") {
                    sse(&picture(image::ImageFormat::Png))
                } else {
                    sse(b"")
                }
            }
            _ => ResponseTemplate::new(404),
        }
    })
    .await
}

fn pool_setup(url: &str) -> DeviceProviderSetup {
    DeviceProviderSetup::Simlock {
        url: url.into(),
        max_minutes: 60,
        max_leases: 1,
    }
}

#[tokio::test]
async fn a_pools_emulator_is_leased_driven_over_adb_and_given_back() {
    let (_server, fake) = pool().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    service
        .save_provider(None, "Pool", pool_setup(&fake.uri), Some(" slk_agent\n"))
        .unwrap();
    let provider = service.provider_entries()[0].provider.id.clone();
    let id = format!("{provider}/android.pixel-9:1");
    assert_eq!(state_of(&service, &id).await, Some(DeviceState::Off));
    // A pool costs nothing, so an agent may start one.
    service.start(&id, InputOrigin::Agent).await.unwrap();
    let asked = fake.body("POST /v1/lease-requests");
    assert_eq!(asked["platform"], "android");
    assert_eq!(asked["device"], "Pixel 9");
    wait_for(&service, &id, DeviceState::Running).await;

    let home = DeviceInput::Key {
        key: DeviceKey::Home,
    };
    service.input(&id, home, InputOrigin::Agent).await.unwrap();
    let sent = fake.body("POST /v1/leases/lse_1/exec");
    assert_eq!(sent["tool"], "adb");
    assert_eq!(
        sent["args"],
        json!([
            "-s",
            "emulator-5556",
            "shell",
            "input",
            "keyevent",
            "KEYCODE_HOME"
        ])
    );
    let still = service.screenshot(&id).await.unwrap();
    assert_eq!((still.screen_width, still.screen_height), (40, 80));

    service.stop(&id, InputOrigin::Person).await.unwrap();
    assert!(!fake.state().leased);
    assert_eq!(state_of(&service, &id).await, Some(DeviceState::Off));
}

#[tokio::test]
async fn a_pool_that_refuses_the_token_says_so_and_offers_nothing() {
    let (_server, fake) = pool().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    service
        .save_provider(None, "Pool", pool_setup(&fake.uri), Some("slk_old"))
        .unwrap();
    let listing = service.list().await;
    assert!(listing.devices.is_empty());
    assert_eq!(listing.hosts[0].state, DeviceHostState::Unreachable);
    let why = listing.hosts[0].message.clone().unwrap();
    assert!(why.contains("refused the access token"), "{why}");
}

#[tokio::test]
async fn a_saved_token_stays_with_its_address_and_out_of_sight() {
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), "https://expo.example.com", true);
    let save = |id: Option<&str>, setup, token: Option<&str>| {
        service.save_provider(id, "Pool", setup, token)
    };
    let here = "https://pool.example.com";
    assert!(save(None, pool_setup(here), None).is_err(), "no token");
    assert!(save(None, pool_setup("http://pool.example.com"), Some("slk_a")).is_err());
    save(None, pool_setup(here), Some("slk_a")).unwrap();
    let entry = service.provider_entries().remove(0);
    let id = entry.provider.id.as_str();
    assert!(entry.has_token);
    let shown = serde_json::to_string(&service.provider_entries()).unwrap();
    let file = std::fs::read_to_string(data.path().join(PROVIDERS_FILE)).unwrap();
    assert!(!shown.contains("slk_a") && !file.contains("slk_a"));

    // The same address keeps its token; another needs its own.
    save(Some(id), pool_setup(here), None).unwrap();
    assert!(save(Some(id), pool_setup("https://other.example.com"), None).is_err());
    save(
        Some(id),
        pool_setup("https://other.example.com"),
        Some("slk_b"),
    )
    .unwrap();
    assert!(
        save(Some(id), eas_setup(false), None).is_err(),
        "another kind"
    );

    service.remove_provider(id).unwrap();
    assert!(service.provider_entries().is_empty());
    assert!(service.remove_provider(id).is_err());
}

#[test]
fn limits_expo_or_a_person_would_not_accept_are_refused() {
    let eas = |app_id: &str, max_minutes, idle_minutes, max_sessions| {
        check_setup(DeviceProviderSetup::Eas {
            app_id: app_id.into(),
            max_minutes,
            idle_minutes,
            max_sessions,
            agents_may_start: false,
        })
    };
    assert!(eas(APP, 115, 115, 8).is_ok());
    assert!(eas("my-app", 30, 5, 1).is_err());
    assert!(eas(APP, 116, 5, 1).is_err());
    assert!(eas(APP, 30, 31, 1).is_err());
    assert!(eas(APP, 30, 0, 1).is_err());
    assert!(eas(APP, 30, 5, 0).is_err());
    assert!(check_token("two words").is_err());
    assert!(check_token("line\nbreak").is_err());
    // No device host's id can be a provider's.
    assert!(is_provider_id("eas.1f2e3d4c") && !hosts::plausible_host_id("eas.1f2e3d4c"));
}

#[tokio::test]
async fn an_agents_command_reaches_only_the_providers_device() {
    let data = tempfile::tempdir().unwrap();
    let reach = Reach {
        exec: Exec::Local,
        tools: Toolchain {
            agent_device: Some("/usr/bin/agent-device".into()),
            ..Toolchain::default()
        },
        home: None,
    };
    let daemon = RemoteDaemon {
        url: Some("https://controller.example.com".into()),
        token: "controller-token".into(),
        bound: vec!["--platform".into(), "ios".into()],
        session: None,
        state_dir: None,
        holds_lease: false,
    };
    assert!(!format!("{daemon:?}").contains("controller-token"));
    let launcher = Launcher::write(
        data.path(),
        &data.path().join("device-tools.json"),
        Path::new("/usr/bin/reind"),
        &reach,
        Bind {
            thread: &ThreadId::new("t1"),
            device: "eas.1/ios-1",
            raw: "ios-1",
            ios: true,
            avd: None,
            daemon: Some(daemon),
        },
    )
    .await
    .unwrap()
    .unwrap();
    let file = launcher.command.with_file_name("target.json");
    let target: Value = serde_json::from_slice(&std::fs::read(file).unwrap()).unwrap();
    let bound: Vec<_> = target["bound"]
        .as_array()
        .unwrap()
        .iter()
        .map(|word| word.as_str().unwrap())
        .collect();
    // rein's own id for the device means nothing to agent-device.
    assert_eq!(bound[..3], ["--platform", "ios", "--session"]);
    assert_eq!(bound.len(), 4);
    assert_eq!(
        target["daemon"],
        json!([
            ["AGENT_DEVICE_DAEMON_AUTH_TOKEN", "controller-token"],
            [
                "AGENT_DEVICE_DAEMON_BASE_URL",
                "https://controller.example.com"
            ]
        ])
    );
}

async fn open(service: &Arc<DeviceService>, thread: &str, id: &str) -> OpenOutcome {
    service
        .open(&ThreadId::new(thread), id, Duration::from_secs(5))
        .await
        .unwrap()
}

#[tokio::test]
async fn a_thread_loses_an_expo_session_that_ended_and_cannot_stop_the_next_one() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, true);
    let id = format!("{provider}/android-1");
    let mut panels = service.subscribe_panels();
    open(&service, "t1", &id).await;
    assert!(panels.recv().await.unwrap().open);
    let provider = service.providers.get(&provider).unwrap();
    let (first, _) = provider.running("android-1").unwrap();

    // Its limit is reached at Expo; nobody here did anything.
    fake.state().sessions[0].3 = "stopped".into();
    eventually(|| service.opened().is_empty()).await;
    let change = panels.recv().await.unwrap();
    assert_eq!((change.thread, change.open), (ThreadId::new("t1"), false));

    let OpenOutcome::Open { shared_with, .. } = open(&service, "t2", &id).await else {
        panic!("it runs");
    };
    assert_eq!(shared_with, 0, "the first thread has nothing open");
    let t1 = ThreadId::new("t1");
    assert!(service.close(&t1, Some(&id), true).await.is_err());
    // A stop that was on its way when the session was replaced.
    assert!(provider.stop("android-1", Some(first)).await.is_err());
    assert_eq!(fake.state().sessions[1].3, "in-progress");
    assert_eq!(service.opened().len(), 1);

    let t2 = ThreadId::new("t2");
    service.close(&t2, Some(&id), true).await.unwrap();
    assert_eq!(fake.state().sessions[1].3, "stopped");
}

#[tokio::test]
async fn a_stop_is_written_down_before_expo_is_asked_and_kept_until_it_is_confirmed() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, false);
    let id = format!("{provider}/ios-1");
    service
        .start_approved(&id, InputOrigin::Person, Some(30))
        .await
        .unwrap();
    wait_for(&service, &id, DeviceState::Running).await;
    let ledger = data.path().join(format!("device/eas/{provider}.json"));
    let stopping = || -> Value {
        let records: Value = serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
        records[0]["stopping"].clone()
    };
    assert_eq!(stopping(), false);

    const STOP: &str = "POST /v2/device-run-sessions/session-1/stop";
    fake.state().stop = Some(503);
    service.set_settings(Some(false), None).unwrap();
    assert_eq!(stopping(), true, "at once, whatever Expo answers");
    eventually(|| fake.count(STOP) >= 2).await;
    assert_eq!(stopping(), true);

    // Accepted, but it has not ended.
    fake.state().stop = Some(200);
    let asked = fake.count(STOP);
    eventually(|| fake.count(STOP) >= asked + 2).await;
    assert_eq!(stopping(), true);

    fake.state().sessions[0].3 = "stopped".into();
    eventually(|| !ledger.exists()).await;
}

#[tokio::test]
async fn a_restart_goes_on_stopping_a_session_instead_of_taking_it_up_again() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let before = service(data.path(), &fake.uri, true);
    let provider = add_eas(&before, false);
    let id = format!("{provider}/ios-1");
    fake.state().sessions.push((
        "session-1".into(),
        "rein ios-1 00000001".into(),
        "ios".into(),
        "in-progress".into(),
    ));
    fake.state().stop = Some(503);
    // What a rein that ended before Expo answered its stop leaves behind.
    let ledger = data.path().join(format!("device/eas/{provider}.json"));
    std::fs::create_dir_all(ledger.parent().unwrap()).unwrap();
    let record = json!([{
        "slot": "ios-1",
        "platform": "ios",
        "name": "rein ios-1 00000001",
        "app_id": APP,
        "session_id": "session-1",
        "created_at": chrono::Utc::now().timestamp_millis(),
        "stopping": true,
    }]);
    std::fs::write(&ledger, record.to_string()).unwrap();

    // Devices is on, so any other session would be taken up again.
    let after = service(data.path(), &fake.uri, true);
    eventually(|| fake.count("POST /v2/device-run-sessions/session-1/stop") >= 2).await;
    assert_eq!(state_of(&after, &id).await, Some(DeviceState::Off));
    assert!(ledger.exists(), "it may still be billed");
    fake.state().stop = None;
    eventually(|| !ledger.exists()).await;
    assert_eq!(fake.state().sessions[0].3, "stopped");
}

#[cfg(unix)]
#[tokio::test]
async fn a_pools_one_session_is_one_threads_at_a_time_and_ends_with_its_lease() {
    use std::os::unix::fs::PermissionsExt as _;

    let (_server, fake) = pool().await;
    let data = tempfile::tempdir().unwrap();
    let bin = tempfile::tempdir().unwrap();
    let program = bin.path().join("agent-device");
    std::fs::write(&program, "#!/bin/sh\nexit 0\n").unwrap();
    std::fs::set_permissions(&program, std::fs::Permissions::from_mode(0o755)).unwrap();
    let path = Some(bin.path().as_os_str().to_owned());
    let service = service_with_path(data.path(), &fake.uri, true, path);
    service
        .save_provider(None, "Pool", pool_setup(&fake.uri), Some("slk_agent"))
        .unwrap();
    let provider = service.provider_entries()[0].provider.id.clone();
    let id = format!("{provider}/android.pixel-9:1");
    let (t1, t2) = (ThreadId::new("t1"), ThreadId::new("t2"));

    let OpenOutcome::Open {
        command: Some(first),
        ..
    } = open(&service, "t1", &id).await
    else {
        panic!("the first thread gets the command");
    };
    let OpenOutcome::Open {
        command: None,
        problem: Some(problem),
        shared_with: 1,
        ..
    } = open(&service, "t2", &id).await
    else {
        panic!("the second thread gets no command");
    };
    assert!(problem.contains("another thread"), "{problem}");
    let OpenOutcome::Open {
        command: Some(again),
        ..
    } = open(&service, "t1", &id).await
    else {
        panic!("its owner keeps the command");
    };
    assert_eq!(again, first);

    service.close(&t1, Some(&id), false).await.unwrap();
    assert!(!first.exists());
    assert!(fake.state().leased, "closing keeps the lease");
    let OpenOutcome::Open {
        command: Some(second),
        ..
    } = open(&service, "t2", &id).await
    else {
        panic!("the session is free");
    };
    assert_ne!(second, first);

    // A person gives it back, and a third thread leases the next one.
    service.stop(&id, InputOrigin::Person).await.unwrap();
    assert!(!second.exists() && service.opened().is_empty());
    let OpenOutcome::Open {
        command: Some(third),
        shared_with: 0,
        ..
    } = open(&service, "t3", &id).await
    else {
        panic!("a new lease has a session of its own");
    };
    assert!(service.close(&t2, Some(&id), true).await.is_err());
    assert!(third.exists() && fake.state().leased);
}

#[tokio::test]
async fn a_command_taken_away_late_leaves_the_threads_next_one_alone() {
    let data = tempfile::tempdir().unwrap();
    let reach = Reach {
        exec: Exec::Local,
        tools: Toolchain {
            agent_device: Some("/usr/bin/agent-device".into()),
            ..Toolchain::default()
        },
        home: None,
    };
    let thread = ThreadId::new("t1");
    let write = async || {
        let bind = Bind {
            thread: &thread,
            device: "R58M123ABC",
            raw: "R58M123ABC",
            ios: false,
            avd: None,
            daemon: None,
        };
        let settings = data.path().join("device-tools.json");
        Launcher::write(data.path(), &settings, Path::new("/reind"), &reach, bind)
            .await
            .unwrap()
            .unwrap()
    };
    let old = write().await;
    let new = write().await;
    drop(old);
    assert!(new.command.exists());
}

#[tokio::test]
async fn a_provider_stays_until_expo_confirms_that_its_sessions_ended() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, false);
    let id = format!("{provider}/ios-1");
    service
        .start_approved(&id, InputOrigin::Person, Some(30))
        .await
        .unwrap();
    wait_for(&service, &id, DeviceState::Running).await;

    const STOP: &str = "POST /v2/device-run-sessions/session-1/stop";
    fake.state().stop = Some(503);
    assert!(service.remove_provider(&provider).is_err());
    eventually(|| fake.count(STOP) >= 1).await;
    // Accepted is not ended.
    fake.state().stop = Some(200);
    let asked = fake.count(STOP);
    eventually(|| fake.count(STOP) >= asked + 2).await;
    assert!(service.remove_provider(&provider).is_err());

    // A restart has all it takes to go on stopping it.
    let ledger = data.path().join(format!("device/eas/{provider}.json"));
    let records: Value = serde_json::from_slice(&std::fs::read(&ledger).unwrap()).unwrap();
    assert_eq!(records[0]["session_id"], "session-1");
    assert_eq!(records[0]["stopping"], true);
    let again = service_with_path(data.path(), &fake.uri, true, None);
    let entry = again.provider_entries().remove(0);
    assert_eq!(entry.provider.id, provider);
    assert!(entry.has_token);

    fake.state().sessions[0].3 = "stopped".into();
    eventually(|| service.remove_provider(&provider).is_ok()).await;
    assert!(service.provider_entries().is_empty());
    let file = std::fs::read_to_string(data.path().join(PROVIDERS_FILE)).unwrap();
    assert!(!file.contains(&provider));
}

#[tokio::test]
async fn a_session_whose_creation_got_no_answer_keeps_its_provider_too() {
    let (_server, fake) = expo().await;
    fake.state().create = Some(500);
    fake.state().stop = Some(503);
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, false);
    let id = format!("{provider}/ios-1");
    let started = service.start_approved(&id, InputOrigin::Person, Some(30));
    assert!(started.await.is_err());
    assert!(service.remove_provider(&provider).is_err());
    assert!(service.provider_entries()[0].has_token);

    fake.state().stop = None;
    eventually(|| service.remove_provider(&provider).is_ok()).await;
    assert_eq!(fake.state().sessions[0].3, "stopped");
}

#[tokio::test]
async fn nothing_starts_on_a_provider_that_was_removed_meanwhile() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let id = add_eas(&service, false);
    // What a start that was on its way holds.
    let provider = service.providers.get(&id).unwrap();
    service.remove_provider(&id).unwrap();
    let late = provider.start("ios-1", InputOrigin::Person, Some(30), None);
    assert!(late.await.is_err());
    assert!(fake.state().got.is_empty(), "Expo was not asked");

    let (_server, fake) = pool().await;
    service
        .save_provider(None, "Pool", pool_setup(&fake.uri), Some("slk_agent"))
        .unwrap();
    let id = service.provider_entries()[0].provider.id.clone();
    let provider = service.providers.get(&id).unwrap();
    service.remove_provider(&id).unwrap();
    let late = provider.start("android.pixel-9:1", InputOrigin::Person, None, None);
    assert!(late.await.is_err());
    assert_eq!(fake.count("POST /v1/lease-requests"), 0);
}

#[tokio::test]
async fn a_token_that_works_is_kept_while_its_sessions_run() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, false);
    let id = format!("{provider}/ios-1");
    let save = |token: Option<&str>| {
        service.save_provider(Some(&provider), "Expo", eas_setup(false), token)
    };
    // With nothing running any token will do, and starts go on after it.
    save(Some("expo-other-token")).unwrap();
    save(Some(TOKEN)).unwrap();
    service
        .start_approved(&id, InputOrigin::Person, Some(30))
        .await
        .unwrap();
    wait_for(&service, &id, DeviceState::Running).await;

    assert!(save(Some("expo-other-token")).is_err());
    save(Some(TOKEN)).unwrap();
    save(None).unwrap();

    // Once Expo refuses it, another one can only help.
    fake.state().revoked = true;
    eventually(|| save(Some("expo-other-token")).is_ok()).await;
    // It can't stop the session, so it may be replaced in turn.
    fake.state().revoked = false;
    eventually(|| save(Some(TOKEN)).is_ok()).await;
    service.stop(&id, InputOrigin::Person).await.unwrap();
    assert_eq!(fake.state().sessions[0].3, "stopped");
}

#[tokio::test]
async fn input_that_waited_out_its_session_never_reaches_the_next_one() {
    const TAP: &str = "POST /vendor/serve-emu/api/tap";
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, true);
    let id = format!("{provider}/android-1");
    open(&service, "t1", &id).await;
    let provider = service.providers.get(&provider).unwrap();
    let tap = || {
        let tap = DeviceInput::Tap { x: 0.5, y: 0.5 };
        service.input(&id, tap, InputOrigin::Person)
    };

    // One is on its way, and another waits for it.
    fake.state().slow_tap = Duration::from_secs(2);
    let first = tokio::spawn(tap());
    eventually(|| fake.count(TAP) == 1).await;
    let waiting = tokio::spawn(tap());
    let aim = service.aim(&id, InputOrigin::Agent);

    fake.state().sessions[0].3 = "stopped".into();
    eventually(|| provider.running("android-1").is_none()).await;
    assert!(tap().await.is_err(), "there is nothing to aim at");
    open(&service, "t2", &id).await;
    fake.state().slow_tap = Duration::ZERO;

    let _ = first.await.unwrap();
    assert!(waiting.await.unwrap().is_err());
    // As the Enter after a text that the first session got.
    let enter = DeviceInput::Key {
        key: DeviceKey::Enter,
    };
    let late = service.input_at(&id, aim, enter, InputOrigin::Agent);
    assert!(late.await.is_err());
    assert_eq!(fake.count(TAP), 1);
    assert_eq!(fake.count("POST /vendor/serve-emu/api/key"), 0);

    tap().await.unwrap();
    assert_eq!(fake.count(TAP), 2);
}

const LIST: &str = "GET /v2/device-run-sessions";
const READ_1: &str = "GET /v2/device-run-sessions/session-1";
const READ_2: &str = "GET /v2/device-run-sessions/session-2";
const STOP_1: &str = "POST /v2/device-run-sessions/session-1/stop";
const OTHER: &str = "expo-other-token";

impl Fake {
    /// Waits until `line` was asked for `times` more from here on. A session
    /// is asked about by one task, so all but the last were acted on.
    async fn asked_again(&self, line: &str, times: usize) {
        let before = self.count(line);
        eventually(|| self.count(line) >= before + times).await;
    }
}

/// [`eas_setup`] with room for two sessions.
fn two_sessions() -> DeviceProviderSetup {
    let mut setup = eas_setup(false);
    if let DeviceProviderSetup::Eas { max_sessions, .. } = &mut setup {
        *max_sessions = 2;
    }
    setup
}

/// Starts `slot` as a person and waits until it runs.
async fn run(service: &Arc<DeviceService>, provider: &str, slot: &str) {
    let id = format!("{provider}/{slot}");
    service
        .start_approved(&id, InputOrigin::Person, Some(30))
        .await
        .unwrap();
    wait_for(service, &id, DeviceState::Running).await;
}

#[tokio::test]
async fn a_token_that_works_again_after_a_refusal_is_kept() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, false);
    let replace = || service.save_provider(Some(&provider), "Expo", eas_setup(false), Some(OTHER));
    run(&service, &provider, "ios-1").await;

    fake.state().refuse = vec![READ_1];
    fake.asked_again(READ_1, 4).await;
    fake.state().refuse.clear();
    fake.asked_again(READ_1, 3).await;
    assert!(replace().is_err(), "it works for the session again");

    // Nor does a refusal outlive the session it was about.
    fake.state().refuse = vec![READ_1];
    fake.asked_again(READ_1, 4).await;
    {
        let mut state = fake.state();
        state.refuse.clear();
        state.sessions[0].3 = "stopped".into();
    }
    wait_for(&service, &format!("{provider}/ios-1"), DeviceState::Off).await;
    run(&service, &provider, "ios-1").await;
    assert!(replace().is_err(), "the next session was made with it");

    // What the refusals to replace it are for: a later rein can stop it.
    let _later = service_with_path(data.path(), &fake.uri, false, None);
    eventually(|| fake.state().sessions[1].3 == "stopped").await;
}

#[tokio::test]
async fn a_token_is_replaced_only_once_it_is_refused_for_every_session() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, false);
    let save =
        |token: &str| service.save_provider(Some(&provider), "Expo", two_sessions(), Some(token));
    save(TOKEN).unwrap();
    run(&service, &provider, "ios-1").await;
    run(&service, &provider, "ios-2").await;

    fake.state().refuse = vec![READ_1];
    fake.asked_again(READ_1, 4).await;
    fake.asked_again(READ_2, 2).await;
    assert!(save(OTHER).is_err(), "it still works for the second one");

    // Only the one it is refused for is left.
    fake.state().sessions[1].3 = "stopped".into();
    eventually(|| save(OTHER).is_ok()).await;

    // The new one is refused too, so the way back is open.
    fake.state().refuse.clear();
    eventually(|| save(TOKEN).is_ok()).await;
    let id = format!("{provider}/ios-1");
    service.stop(&id, InputOrigin::Person).await.unwrap();
    assert_eq!(fake.state().sessions[0].3, "stopped");
}

#[tokio::test]
async fn an_answer_on_its_way_can_still_keep_the_token() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, false);
    let replace = || service.save_provider(Some(&provider), "Expo", eas_setup(false), Some(OTHER));
    run(&service, &provider, "ios-1").await;

    fake.state().refuse = vec![READ_1];
    fake.asked_again(READ_1, 4).await;
    let before = {
        let mut state = fake.state();
        state.refuse.clear();
        state.slow_read = Duration::from_secs(1);
        state.got.iter().filter(|got| got.line == READ_1).count()
    };
    eventually(|| fake.count(READ_1) > before).await;
    // Until now Expo only refused it, but this answer will say otherwise.
    assert!(replace().is_err());
    fake.state().slow_read = Duration::ZERO;
    fake.asked_again(READ_1, 2).await;
    assert!(replace().is_err());
}

#[tokio::test]
async fn nothing_is_started_or_asked_while_the_token_is_replaced() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, false);
    service
        .save_provider(Some(&provider), "Expo", two_sessions(), None)
        .unwrap();
    run(&service, &provider, "ios-1").await;
    let provider = service.providers.get(&provider).unwrap();
    let Backend::Eas(eas) = &provider.backend else {
        panic!("it is Expo's");
    };
    assert!(!eas.freeze_for(OTHER), "the saved token works");

    fake.state().refuse = vec![READ_1];
    eventually(|| eas.freeze_for(OTHER)).await;
    let asked = fake.state().got.len();
    let late = provider.start("ios-2", InputOrigin::Person, Some(30), None);
    let error = late.await.unwrap_err();
    assert!(error.message.contains("being changed"), "{}", error.message);
    tokio::time::sleep(POLL * 10).await;
    assert_eq!(fake.state().got.len(), asked);

    // It was not replaced after all.
    eas.thaw();
    fake.asked_again(READ_1, 1).await;
    provider
        .start("ios-2", InputOrigin::Person, Some(30), None)
        .await
        .unwrap();
    assert!(!eas.freeze_for(OTHER), "it made another session");
}

#[tokio::test]
async fn a_session_without_an_id_is_stopped_with_whichever_token_finds_it() {
    let (_server, fake) = expo().await;
    {
        let mut state = fake.state();
        state.create = Some(500);
        state.stop = Some(503);
        state.refuse = vec![LIST];
    }
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, false);
    let id = format!("{provider}/ios-1");
    let save =
        |token: &str| service.save_provider(Some(&provider), "Expo", eas_setup(false), Some(token));
    let started = service.start_approved(&id, InputOrigin::Person, Some(30));
    assert!(started.await.is_err());

    // Expo goes on refusing to say whether there is a session.
    eventually(|| save(OTHER).is_ok()).await;
    fake.state().refuse.clear();
    eventually(|| save(TOKEN).is_ok()).await;

    // This one finds it, so it is kept until the session has ended.
    fake.asked_again(STOP_1, 2).await;
    assert!(save(OTHER).is_err());
    fake.state().stop = None;
    eventually(|| fake.state().sessions[0].3 == "stopped").await;
    eventually(|| save(OTHER).is_ok()).await;
}

#[tokio::test]
async fn a_token_that_may_read_a_session_but_not_stop_it_can_be_replaced() {
    let (_server, fake) = expo().await;
    let data = tempfile::tempdir().unwrap();
    let service = service(data.path(), &fake.uri, true);
    let provider = add_eas(&service, false);
    let save =
        |token: &str| service.save_provider(Some(&provider), "Expo", eas_setup(false), Some(token));
    run(&service, &provider, "ios-1").await;

    fake.state().refuse = vec![STOP_1];
    service.providers.get(&provider).unwrap().stop_all();
    fake.asked_again(READ_1, 2).await;
    eventually(|| save(OTHER).is_ok()).await;

    fake.state().refuse.clear();
    eventually(|| save(TOKEN).is_ok()).await;
    eventually(|| fake.state().sessions[0].3 == "stopped").await;
}
