//! End-to-end tests for the local daemon.
//!
//! Each test boots a real axum server on an ephemeral port with `FakeHarness`,
//! connects a real `tokio-tungstenite` client and drives the wire protocol.

use std::collections::VecDeque;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

/// Default event budget. Generous because CI and shared dev machines are
/// slow; the tests assert on events, never on this timeout elapsing.
const EVENT_TIMEOUT: Duration = Duration::from_secs(20);

/// Hang guard for one websocket frame; slow-harness tests rely on it being
/// longer than their configured delay.
const FRAME_TIMEOUT: Duration = Duration::from_secs(30);

use futures::{SinkExt, StreamExt};
use rein_core::LifecycleSettings;
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::threads::ThreadManagerOptions;
use rein_harness::FakeHarness;
use rein_protocol::{
    AgentState, ApprovalDecision, AutoResumePolicy, ClientFrame, ClientRequest, DeviceId,
    DeviceInfo, Event, ForgeCredentialSource, ForgeKind, HarnessKind, HostId, Item,
    LinearProjectTeam, MessageRole, ProtoError, ProtoErrorCode, ProxyProfileDraft, ResponseBody,
    ResumeState, ServerFrame, TextGenerationSettings, ThreadFilter, ThreadId, ThreadSection,
    ThreadTab, TitleModelMode, TitleModelSetting, ToolCallStatus, Topic, TurnStatus, UsageGroupBy,
    UsageRange, UsageScope,
};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::{
    MaybeTlsStream, WebSocketStream, connect_async,
    tungstenite::{Message, client::IntoClientRequest, http::HeaderValue},
};

struct TestDaemon {
    addr: std::net::SocketAddr,
    token: String,
    _dir: Option<tempfile::TempDir>,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
    /// The running daemon's host inventory, where the harness kept it.
    hosts: Option<Arc<rein_daemon::hosts::HostInventory>>,
    /// The running daemon's harness install admission, where kept.
    installs: Option<Arc<rein_daemon::harness_versions::MachineInstalls>>,
}

impl TestDaemon {
    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = self.task.await;
    }
}

/// A registry that is unreachable, so tests never touch the network.
struct OfflineRegistry;

#[async_trait::async_trait]
impl rein_harness::RegistryClient for OfflineRegistry {
    async fn latest(&self, _package: &str) -> Option<String> {
        None
    }
}

/// An update runner that fails, so a test can never touch a real global CLI.
struct RefusingRunner;

#[async_trait::async_trait]
impl rein_harness::UpdateRunner for RefusingRunner {
    async fn run(
        &self,
        _command: &rein_harness::UpdateCommand,
        _on_line: &(dyn Fn(rein_harness::UpdateLine) + Send + Sync),
    ) -> Result<i32, String> {
        Err("tests never run a real update".to_owned())
    }
}

async fn boot() -> TestDaemon {
    boot_with(
        ThreadManagerOptions {
            settings: LifecycleSettings::default()
                .with_working_exit_grace(chrono::TimeDelta::milliseconds(80))
                .with_stale_bypass(chrono::TimeDelta::seconds(60)),
            tick_interval: Duration::from_millis(20),
            clock: None,
        },
        FakeHarness::new(),
    )
    .await
}

async fn boot_with(options: ThreadManagerOptions, harness: FakeHarness) -> TestDaemon {
    boot_inner(options, harness, false).await
}

/// A daemon whose catalog holds only the fake harness, so the host's real
/// global CLIs are never detected, listed or updated.
async fn boot_isolated() -> TestDaemon {
    boot_inner(ThreadManagerOptions::default(), FakeHarness::new(), true).await
}

async fn boot_inner(
    options: ThreadManagerOptions,
    harness: FakeHarness,
    isolated: bool,
) -> TestDaemon {
    boot_inner_with_text_generation(options, harness, isolated, None).await
}

async fn boot_inner_with_text_generation(
    options: ThreadManagerOptions,
    harness: FakeHarness,
    isolated: bool,
    text_generation: Option<Arc<rein_daemon::text_generation::TextGenerationService>>,
) -> TestDaemon {
    let dir = tempfile::tempdir().expect("tempdir");
    boot_in_dir(dir, options, harness, isolated, text_generation, None).await
}

/// Boots an isolated daemon whose Linear client talks to `endpoint`.
async fn boot_with_linear_endpoint(endpoint: impl Into<String>) -> TestDaemon {
    let dir = tempfile::tempdir().expect("tempdir");
    boot_in_dir(
        dir,
        ThreadManagerOptions::default(),
        FakeHarness::new(),
        true,
        None,
        Some(endpoint.into()),
    )
    .await
}

async fn boot_in_dir(
    dir: tempfile::TempDir,
    options: ThreadManagerOptions,
    harness: FakeHarness,
    isolated: bool,
    text_generation: Option<Arc<rein_daemon::text_generation::TextGenerationService>>,
    linear_endpoint: Option<String>,
) -> TestDaemon {
    boot_at(
        dir.path().to_path_buf(),
        Some(dir),
        options,
        harness,
        isolated,
        text_generation,
        linear_endpoint,
    )
    .await
}

/// Boots a daemon over a data directory the caller keeps alive, so a test can
/// stop it, change what is stored and boot again.
async fn boot_at(
    data_dir: std::path::PathBuf,
    owned: Option<tempfile::TempDir>,
    options: ThreadManagerOptions,
    harness: FakeHarness,
    isolated: bool,
    text_generation: Option<Arc<rein_daemon::text_generation::TextGenerationService>>,
    linear_endpoint: Option<String>,
) -> TestDaemon {
    let token_dir = data_dir.clone();
    let config = Config {
        data_dir,
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    };

    let mut builder = DaemonBuilder::new(config)
        // Titles never spawn the machine's own Claude Code.
        .without_title_agents()
        .with_harness_registry(Arc::new(OfflineRegistry))
        // No test may run a package manager against the machine's real CLIs.
        .with_update_runner(Arc::new(RefusingRunner))
        .with_lifecycle(options);
    if let Some(service) = text_generation {
        builder = builder.with_text_generation(service);
    }
    if let Some(endpoint) = linear_endpoint {
        builder = builder.with_linear_endpoint(endpoint);
    }
    builder = if isolated {
        builder.with_catalog(Arc::new(
            rein_daemon::harnesses::StaticHarnessCatalog::with(Arc::new(harness)),
        ))
    } else {
        builder.with_harness(Arc::new(harness))
    };
    let daemon = builder.build().await.expect("build daemon");
    let installs = daemon.harness_installs();
    let token = TokenStore::new(&token_dir)
        .load()
        .expect("read token")
        .expect("token exists");
    let bound = daemon.bind().await.expect("bind daemon");
    let addr = bound.local_addr();
    let hosts = bound.host_inventory();
    let (shutdown, rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        bound
            .serve(async move {
                let _ = rx.await;
            })
            .await
    });

    TestDaemon {
        addr,
        token,
        _dir: owned,
        shutdown: Some(shutdown),
        task,
        hosts: Some(hosts),
        installs: Some(installs),
    }
}

/// A clock the test moves by hand.
///
/// Lifecycle windows (post-turn grace, auto-settle, snooze, a provider reset)
/// are then crossed on the test's step, so a slow CI machine cannot skip a tab
/// or expire a snooze before the assertion runs.
#[derive(Clone, Debug)]
struct ManualClock {
    millis: Arc<std::sync::atomic::AtomicI64>,
}

impl ManualClock {
    fn new() -> Self {
        Self {
            millis: Arc::new(std::sync::atomic::AtomicI64::new(
                chrono::Utc::now().timestamp_millis(),
            )),
        }
    }

    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        chrono::DateTime::from_timestamp_millis(
            self.millis.load(std::sync::atomic::Ordering::SeqCst),
        )
        .expect("a valid timestamp")
    }

    fn advance(&self, delta: chrono::TimeDelta) {
        self.millis.fetch_add(
            delta.num_milliseconds(),
            std::sync::atomic::Ordering::SeqCst,
        );
    }
}

impl rein_daemon::threads::Clock for ManualClock {
    fn now(&self) -> chrono::DateTime<chrono::Utc> {
        ManualClock::now(self)
    }

    /// This integration clock only drives wall-time lifecycle windows; no test
    /// here waits on a retry deadline, so a real monotonic reading is enough.
    fn monotonic(&self) -> std::time::Instant {
        std::time::Instant::now()
    }
}

/// Options that read `clock`, so every derived placement is the test's call.
fn clocked_options(clock: &ManualClock, settings: LifecycleSettings) -> ThreadManagerOptions {
    ThreadManagerOptions {
        settings,
        tick_interval: Duration::from_millis(20),
        clock: Some(Arc::new(clock.clone())),
    }
}

struct Client {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    pending: VecDeque<(u64, Event)>,
}

impl Client {
    async fn connect(daemon: &TestDaemon) -> Self {
        let url = format!("ws://{}/ws?token={}", daemon.addr, daemon.token);
        let (ws, _) = connect_async(url).await.expect("connect");
        Self {
            ws,
            next_id: 1,
            pending: VecDeque::new(),
        }
    }

    async fn connect_with_protocol(daemon: &TestDaemon, protocol: &str) -> Self {
        let mut request = format!("ws://{}/ws", daemon.addr)
            .into_client_request()
            .expect("request");
        request.headers_mut().insert(
            "sec-websocket-protocol",
            HeaderValue::from_str(protocol).expect("header value"),
        );
        let (ws, _) = connect_async(request).await.expect("connect with protocol");
        Self {
            ws,
            next_id: 1,
            pending: VecDeque::new(),
        }
    }

    async fn send(&mut self, body: ClientRequest) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let frame = ClientFrame { id, body };
        self.ws
            .send(Message::Text(serde_json::to_string(&frame).unwrap().into()))
            .await
            .expect("send frame");
        id
    }

    async fn send_raw(&mut self, text: &str) {
        self.ws
            .send(Message::Text(text.to_owned().into()))
            .await
            .expect("send raw");
    }

    async fn send_binary(&mut self, bytes: Vec<u8>) {
        self.ws
            .send(Message::Binary(bytes.into()))
            .await
            .expect("send binary");
    }

    async fn read_frame(&mut self) -> ServerFrame {
        loop {
            // A hang guard only: tests that configure a slow harness send need
            // a single frame to arrive later than the usual event budget.
            let message = tokio::time::timeout(FRAME_TIMEOUT, self.ws.next())
                .await
                .expect("timed out waiting for a frame")
                .expect("socket closed")
                .expect("websocket error");
            match message {
                Message::Text(text) => {
                    return serde_json::from_str(&text).expect("parse ServerFrame");
                }
                Message::Close(_) => panic!("server closed the connection unexpectedly"),
                Message::Binary(_) | Message::Ping(_) | Message::Pong(_) | Message::Frame(_) => {}
            }
        }
    }

    /// The answers to several requests in flight at once, in `ids` order,
    /// whichever order the daemon sends them in.
    async fn responses(&mut self, ids: &[u64]) -> Vec<Result<ResponseBody, ProtoError>> {
        let mut answers: std::collections::HashMap<u64, Result<ResponseBody, ProtoError>> =
            std::collections::HashMap::new();
        while answers.len() < ids.len() {
            match self.read_frame().await {
                ServerFrame::Response { id, result } if ids.contains(&id) => {
                    answers.insert(id, result);
                }
                ServerFrame::Event { seq, event } => self.pending.push_back((seq, event)),
                _ => {}
            }
        }
        ids.iter()
            .map(|id| answers.remove(id).expect("every id answered"))
            .collect()
    }

    async fn response(&mut self, id: u64) -> Result<ResponseBody, ProtoError> {
        loop {
            match self.read_frame().await {
                ServerFrame::Response {
                    id: response_id,
                    result,
                } if response_id == id => return result,
                ServerFrame::Event { seq, event } => self.pending.push_back((seq, event)),
                _ => {}
            }
        }
    }

    async fn request(&mut self, body: ClientRequest) -> Result<ResponseBody, ProtoError> {
        let id = self.send(body).await;
        self.response(id).await
    }

    async fn next_event(&mut self) -> (u64, Event) {
        if let Some(event) = self.pending.pop_front() {
            return event;
        }
        loop {
            match self.read_frame().await {
                ServerFrame::Event { seq, event } => return (seq, event),
                ServerFrame::Response { .. }
                | ServerFrame::TerminalEvent { .. }
                | ServerFrame::ProxyEvent { .. }
                | ServerFrame::UsageEvent { .. }
                | ServerFrame::AccountLimitsChanged { .. }
                | ServerFrame::HarnessEvent { .. }
                | ServerFrame::HarnessSetupEvent { .. }
                | ServerFrame::HarnessModelsEvent { .. }
                | ServerFrame::HostUpdateEvent { .. }
                | ServerFrame::HostUpdateAvailable { .. }
                | ServerFrame::FolderBadges { .. }
                | ServerFrame::GitStatusChanged { .. }
                | ServerFrame::HostLoadChanged { .. }
                | ServerFrame::MachineAppearance { .. }
                | ServerFrame::HomeWidgetsChanged { .. }
                | ServerFrame::ScheduleEvent { .. }
                | ServerFrame::ImportEvent { .. }
                | ServerFrame::ProjectCloneEvent { .. }
                | ServerFrame::ProjectActionEvent { .. }
                | ServerFrame::LocalServersChanged { .. }
                | ServerFrame::TunnelClosed { .. }
                | ServerFrame::BrowserCall { .. }
                | ServerFrame::BrowserAgentChanged { .. }
                | ServerFrame::AppAppearanceCall { .. }
                | ServerFrame::ServerBrowserChanged { .. }
                | ServerFrame::ServerBrowserStreamEnded { .. }
                | ServerFrame::DeviceStreamEnded { .. }
                | ServerFrame::DevicesEnabled { .. }
                | ServerFrame::DevicePanel { .. }
                | ServerFrame::ThreadGroupsChanged { .. }
                | ServerFrame::DamagedThreadCountChanged { .. }
                | ServerFrame::ThreadMovesChanged { .. }
                | ServerFrame::Watermark { .. } => {}
            }
        }
    }

    /// The next event of the journal. The host list, sent again once the
    /// installed harnesses are known, is not one: it carries the sequence the
    /// connection is at.
    async fn next_journal_event(&mut self) -> (u64, Event) {
        loop {
            let (seq, event) = self.next_event().await;
            if !matches!(event, Event::HostsChanged { .. }) {
                return (seq, event);
            }
        }
    }

    async fn wait_event(&mut self, predicate: impl Fn(&Event) -> bool) -> (u64, Event) {
        self.wait_event_within(EVENT_TIMEOUT, predicate).await
    }

    /// Like `wait_event` with an explicit budget. A budget must exceed any
    /// harness delay the test configures, or the wait races the delay.
    async fn wait_event_within(
        &mut self,
        budget: Duration,
        predicate: impl Fn(&Event) -> bool,
    ) -> (u64, Event) {
        tokio::time::timeout(budget, async {
            loop {
                let (seq, event) = self.next_event().await;
                if predicate(&event) {
                    return (seq, event);
                }
            }
        })
        .await
        .expect("timed out waiting for an event")
    }

    async fn hello(&mut self) -> ResponseBody {
        self.request(ClientRequest::Hello {
            protocol_version: rein_protocol::PROTOCOL_VERSION,
            device: device(),
        })
        .await
        .expect("hello")
    }

    async fn wait_for_turn_completed(&mut self) -> (u64, TurnStatus) {
        let (seq, event) = self
            .wait_event(|event| matches!(event, Event::TurnCompleted { .. }))
            .await;
        match event {
            Event::TurnCompleted { status, .. } => (seq, status),
            _ => unreachable!(),
        }
    }

    async fn wait_for_tab(&mut self, tab: ThreadTab) -> (u64, rein_protocol::ThreadSummary) {
        let (seq, event) = self
            .wait_event(
                |event| matches!(event, Event::ThreadUpserted(summary) if summary.tab == tab),
            )
            .await;
        match event {
            Event::ThreadUpserted(summary) => (seq, summary),
            _ => unreachable!(),
        }
    }
}

fn device() -> DeviceInfo {
    DeviceInfo {
        device_id: DeviceId::new("dev_test"),
        name: "integration test".into(),
        platform: "linux".into(),
        app_version: "0.1.0".into(),
    }
}

/// The daemon exposes its id through Hello/ListHosts; probe with a fresh client
/// so the test's own event buffer stays clean.
async fn host_id_for(daemon: &TestDaemon) -> HostId {
    let mut probe = Client::connect(daemon).await;
    probe.hello().await;
    match probe.request(ClientRequest::ListHosts).await.unwrap() {
        ResponseBody::Hosts { hosts } => hosts[0].host_id.clone(),
        other => panic!("unexpected host response: {other:?}"),
    }
}

async fn create_with_host(
    client: &mut Client,
    host: HostId,
    prompt: &str,
    harness: HarnessKind,
) -> rein_protocol::ThreadSummary {
    create_with_model(client, host, prompt, harness, "fake-model").await
}

async fn create_with_model(
    client: &mut Client,
    host: HostId,
    prompt: &str,
    harness: HarnessKind,
    model: &str,
) -> rein_protocol::ThreadSummary {
    create_in_workspace(client, host, "/tmp/rein-workspace", prompt, harness, model).await
}

/// Creates a thread whose workspace is a real folder on this host.
async fn create_in_workspace(
    client: &mut Client,
    host: HostId,
    workspace: &str,
    prompt: &str,
    harness: HarnessKind,
    model: &str,
) -> rein_protocol::ThreadSummary {
    let result = client
        .request(ClientRequest::CreateThread {
            host,
            harness,
            agent_id: None,
            workspace_path: workspace.into(),
            model: model.into(),
            prompt: prompt.into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread");
    match result {
        ResponseBody::ThreadCreated { summary, .. } => summary,
        other => panic!("unexpected CreateThread response: {other:?}"),
    }
}

/// Runs one git command and returns its trimmed stdout.
fn git_in(dir: &Path, args: &[&str]) -> String {
    let output = std::process::Command::new("git")
        .arg("-C")
        .arg(dir)
        .args(args)
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("run git");
    assert!(
        output.status.success(),
        "git {args:?} failed: {}",
        String::from_utf8_lossy(&output.stderr)
    );
    String::from_utf8_lossy(&output.stdout).trim().to_owned()
}

/// A repository with one commit and two tracked files.
fn git_repo() -> tempfile::TempDir {
    let dir = tempfile::tempdir().expect("repo");
    git_in(dir.path(), &["init", "-b", "main"]);
    git_in(dir.path(), &["config", "user.name", "rein test"]);
    git_in(
        dir.path(),
        &["config", "user.email", "test@example.invalid"],
    );
    git_in(dir.path(), &["config", "commit.gpgsign", "false"]);
    std::fs::write(dir.path().join("a.txt"), "one\n").expect("write");
    std::fs::write(dir.path().join("b.txt"), "two\n").expect("write");
    git_in(dir.path(), &["add", "a.txt", "b.txt"]);
    git_in(dir.path(), &["commit", "-m", "Initial commit"]);
    dir
}

#[tokio::test]
async fn healthz_reports_no_active_turns_when_idle() {
    let daemon = boot().await;
    let health: serde_json::Value = reqwest::get(format!("http://{}/healthz", daemon.addr))
        .await
        .expect("fetch healthz")
        .json()
        .await
        .expect("parse healthz");
    assert_eq!(health["status"], "ok");
    assert_eq!(health["version"], rein_daemon::version());
    assert_eq!(health["active_turns"], 0);
    assert_eq!(health["restart_idle"], true);
    daemon.stop().await;
}

#[tokio::test]
async fn a_background_agent_keeps_the_daemon_busy_after_its_turn_ends() {
    use rein_harness::{HarnessEvent, NativeBackgroundTask};

    let harness = FakeHarness::with_events(vec![
        HarnessEvent::BackgroundWork {
            tasks: vec![NativeBackgroundTask {
                task_id: "review".into(),
                kind: rein_protocol::WaitTaskKind::Agent,
                label: None,
            }],
            wakeup_at: None,
            crons: Vec::new(),
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Default::default(),
        },
    ])
    .with_resumable_sessions();
    let daemon = boot_inner(ThreadManagerOptions::default(), harness, true).await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    create_with_host(&mut client, host, "review", HarnessKind::ClaudeCode).await;
    client.wait_for_turn_completed().await;
    let health: serde_json::Value = reqwest::get(format!("http://{}/healthz", daemon.addr))
        .await
        .unwrap()
        .json()
        .await
        .unwrap();
    assert_eq!(health["active_turns"], 0);
    assert_eq!(health["restart_idle"], false);
    assert!(
        rein_daemon::update::check_daemon_idle(daemon.addr, false, false)
            .await
            .is_err()
    );
    daemon.stop().await;
}

#[tokio::test]
async fn an_active_turn_blocks_the_update_guard() {
    // An empty script leaves the first turn running, so `/healthz` reports it
    // for as long as this test takes.
    let daemon = boot_with(
        ThreadManagerOptions {
            settings: LifecycleSettings::default()
                .with_working_exit_grace(chrono::TimeDelta::milliseconds(80))
                .with_stale_bypass(chrono::TimeDelta::seconds(60)),
            tick_interval: Duration::from_millis(20),
            clock: None,
        },
        FakeHarness::with_events(Vec::new()),
    )
    .await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    create_with_host(
        &mut client,
        host,
        "update me after this turn",
        HarnessKind::ClaudeCode,
    )
    .await;

    let health: serde_json::Value = reqwest::get(format!("http://{}/healthz", daemon.addr))
        .await
        .expect("fetch healthz")
        .json()
        .await
        .expect("parse healthz");
    assert!(
        health["active_turns"].as_u64().expect("active_turns") >= 1,
        "the turn must still be running: {health}"
    );

    let refused = rein_daemon::update::check_daemon_idle(daemon.addr, false, false)
        .await
        .expect_err("an active turn must block an update");
    assert!(refused.to_string().contains("active turn"), "{refused}");
    assert!(refused.to_string().contains("--force"), "{refused}");

    // `--force` overrides the busy guard; it only prints a warning.
    rein_daemon::update::check_daemon_idle(daemon.addr, false, true)
        .await
        .expect("--force overrides the busy guard");

    daemon.stop().await;
}

#[tokio::test]
async fn rejects_missing_and_wrong_tokens() {
    let daemon = boot().await;
    let url = format!("ws://{}/ws", daemon.addr);
    assert!(connect_async(url).await.is_err(), "no token must fail");

    let wrong = format!("ws://{}/ws?token=wrong", daemon.addr);
    assert!(connect_async(wrong).await.is_err(), "wrong token must fail");

    let good = format!("ws://{}/ws?token={}", daemon.addr, daemon.token);
    assert!(connect_async(good).await.is_ok(), "query token must work");

    let mut header_client =
        Client::connect_with_protocol(&daemon, &format!("bearer.{}", daemon.token)).await;
    header_client.hello().await;

    daemon.stop().await;
}

#[tokio::test]
async fn hello_says_the_daemons_clock() {
    // A client compares the daemon's timestamps on the daemon's clock, so a
    // computer whose clock is off is not misread: the hello says what it is.
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    let before = chrono::Utc::now();
    let hello = client.hello().await;
    let after = chrono::Utc::now();
    match hello {
        ResponseBody::Hello { daemon_now, .. } => {
            let now = daemon_now.expect("this daemon says its clock");
            assert!(before <= now && now <= after, "stamped while answering");
        }
        other => panic!("unexpected hello: {other:?}"),
    }
    daemon.stop().await;
}

#[tokio::test]
async fn hello_says_this_machines_load() {
    // Every new daemon reports its load (ADR-140), so a client knows it can
    // show the notice and offer Stop.
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    match client.hello().await {
        ResponseBody::Hello { host_load, .. } => {
            let load = host_load.expect("this daemon reports its load");
            assert!(load.answers_capacity, "a client may ask for its room");
        }
        other => panic!("unexpected hello: {other:?}"),
    }
    // The first sample is taken as the daemon starts; until then there is none.
    let mut capacity = None;
    for _ in 0..200 {
        match client.request(ClientRequest::GetMachineCapacity).await {
            Ok(ResponseBody::MachineCapacity { capacity: read }) => capacity = read,
            other => panic!("unexpected answer: {other:?}"),
        }
        if capacity.is_some() {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(50)).await;
    }
    let capacity = capacity.expect("a sample");
    assert!(!capacity.is_stale(), "{capacity:?}");
    // A thread this daemon does not have is refused, not silently ignored.
    let missing = client
        .request(ClientRequest::ForceStopAgent {
            thread_id: rein_protocol::ThreadId::new("thr_missing"),
            agent_id: None,
        })
        .await;
    assert!(missing.is_err(), "{missing:?}");
}

#[tokio::test]
async fn a_development_build_says_it_cannot_be_updated_from_elsewhere() {
    // The loopback session holds every scope, but a test build has no
    // signing key, so it reports why not and refuses a preparation
    // (ADR-095).
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    match client.hello().await {
        ResponseBody::Hello { self_update, .. } => {
            let self_update = self_update.expect("this daemon reports it");
            assert!(self_update.allowed);
            assert!(!self_update.busy);
            assert_eq!(self_update.method, rein_protocol::SelfUpdateMethod::None);
            assert_eq!(
                self_update.blocked,
                Some(rein_protocol::SelfUpdateBlock::DevBuild)
            );
        }
        other => panic!("unexpected hello: {other:?}"),
    }
    let answer = client
        .request(ClientRequest::PrepareHostUpdate {
            request_id: "r1".into(),
        })
        .await
        .expect("answered");
    assert_eq!(
        answer,
        ResponseBody::HostUpdate {
            refused: Some(rein_protocol::HostUpdateFailure::Unavailable {
                blocked: Some(rein_protocol::SelfUpdateBlock::DevBuild)
            })
        }
    );
    let answer = client
        .request(ClientRequest::CommitHostUpdate {
            request_id: "r1".into(),
            stop_running_turns: false,
            stop_terminals: None,
        })
        .await
        .expect("answered");
    assert_eq!(
        answer,
        ResponseBody::HostUpdate {
            refused: Some(rein_protocol::HostUpdateFailure::NotPrepared)
        }
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_computer_colour_reaches_every_connected_device_and_the_next_hello() {
    // The colour lives on the daemon, so a phone and a desktop show the same
    // mark, and one device's change reaches the other live (ADR-150).
    let daemon = boot().await;
    let mut desktop = Client::connect(&daemon).await;
    let mut phone = Client::connect(&daemon).await;
    match desktop.hello().await {
        ResponseBody::Hello {
            machine_appearance,
            appearance,
            ..
        } => {
            assert!(machine_appearance, "this daemon stores a colour");
            assert_eq!(appearance.color, None, "no colour until one is picked");
        }
        other => panic!("unexpected hello: {other:?}"),
    }
    phone.hello().await;

    let violet = rein_protocol::MachineAppearance {
        color: Some(rein_protocol::MachineColor::Violet),
    };
    let answer = desktop
        .request(ClientRequest::SetMachineAppearance { appearance: violet })
        .await
        .expect("saved");
    assert_eq!(
        answer,
        ResponseBody::MachineAppearance { appearance: violet }
    );

    let heard = tokio::time::timeout(EVENT_TIMEOUT, async {
        loop {
            if let ServerFrame::MachineAppearance { appearance } = phone.read_frame().await {
                return appearance;
            }
        }
    })
    .await
    .expect("the other device hears the change");
    assert_eq!(heard, violet);

    let mut later = Client::connect(&daemon).await;
    match later.hello().await {
        ResponseBody::Hello { appearance, .. } => assert_eq!(appearance, violet),
        other => panic!("unexpected hello: {other:?}"),
    }
    daemon.stop().await;
}

#[tokio::test]
async fn creates_streams_and_moves_between_active_pinned_and_settled() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    let hello = client.hello().await;
    match hello {
        ResponseBody::Hello {
            protocol_version,
            hosts,
            account_limits,
            usage_prices,
            usage_hidden_models,
            usage_model_merges,
            client_message_ids,
            connect_sign_in,
            thread_search,
            ..
        } => {
            assert_eq!(protocol_version, rein_protocol::PROTOCOL_VERSION);
            assert!(thread_search, "this daemon searches messages (ADR-110)");
            assert!(
                connect_sign_in,
                "the local socket may sign this computer in (ADR-096)"
            );
            assert!(
                client_message_ids,
                "this daemon deduplicates resent messages"
            );
            assert!(account_limits, "this daemon reads account limits");
            assert!(usage_prices, "this daemon keeps custom prices");
            assert!(usage_hidden_models, "this daemon keeps hidden models");
            assert!(usage_model_merges, "this daemon merges models");
            assert!(hosts[0].online);
            assert_eq!(hosts[0].host_id, host);
            // The daemon answers while it still asks each installed CLI for
            // its version (ADR-178). It says so, and sends the list once it
            // knows.
            let harnesses = if hosts[0].harnesses_detecting {
                assert!(hosts[0].harnesses.is_empty(), "{:?}", hosts[0]);
                let (_, event) = client
                    .wait_event(|event| matches!(event, Event::HostsChanged { .. }))
                    .await;
                let Event::HostsChanged { hosts, .. } = event else {
                    unreachable!()
                };
                assert!(!hosts[0].harnesses_detecting, "{:?}", hosts[0]);
                hosts[0].harnesses.clone()
            } else {
                hosts[0].harnesses.clone()
            };
            // The fake harness stands in for Claude Code. The host lists only
            // CLIs actually installed (#139), so Codex or Antigravity appear
            // only on a machine that has them; a CI runner does not.
            assert!(harnesses.contains(&HarnessKind::ClaudeCode));
        }
        other => panic!("unexpected hello: {other:?}"),
    }

    let summary = create_with_host(
        &mut client,
        host.clone(),
        "ship the daemon",
        HarnessKind::ClaudeCode,
    )
    .await;
    assert_eq!(summary.tab, ThreadTab::Working);
    assert_eq!(summary.title, "ship the daemon");
    assert_eq!(summary.host, host);
    let thread_id = summary.thread_id.clone();

    let (_, event) = client
        .wait_event(|event| matches!(event, Event::MessageDelta { .. }))
        .await;
    match event {
        Event::MessageDelta { text, .. } => assert_eq!(text, "echo: ship the daemon"),
        _ => unreachable!(),
    }

    let (_, status) = client.wait_for_turn_completed().await;
    assert_eq!(status, TurnStatus::Completed);

    // Working -> Done is a clock-derived transition emitted by the ticker.
    let (_, done) = client.wait_for_tab(ThreadTab::Done).await;
    assert_eq!(done.thread_id, thread_id);
    assert!(done.unread);
    assert!(done.needs_attention);
    // The daemon finished the turn; nobody placed it.
    assert!(!done.placed_by_user);

    assert_eq!(done.lifecycle.section, Some(ThreadSection::Active));

    // Another client's pin arrives as the same plain summary, but names the
    // placement so a notifier does not call it "Finished".
    let mut other = Client::connect(&daemon).await;
    other.hello().await;
    other
        .request(ClientRequest::PinThread {
            thread_id: thread_id.clone(),
            order_key: Some("m".into()),
            section_keys: None,
        })
        .await
        .expect("pin");
    let (_, event) = other
        .wait_event(|event| matches!(event, Event::ThreadUpserted(summary) if summary.pinned))
        .await;
    let Event::ThreadUpserted(pinned) = event else {
        unreachable!()
    };
    assert!(pinned.placed_by_user);
    assert_eq!(pinned.lifecycle.section, Some(ThreadSection::Pinned));
    assert_eq!(pinned.lifecycle.pin_order_key.as_deref(), Some("m"));

    // The legacy Settled move settles, clears the pin and marks it read.
    let result = client
        .request(ClientRequest::SetThreadTab {
            thread_id: thread_id.clone(),
            tab: ThreadTab::Settled,
            pinned: false,
        })
        .await
        .expect("settle");
    assert_eq!(result, ResponseBody::Ack);
    let (_, settled) = client.wait_for_tab(ThreadTab::Settled).await;
    assert!(!settled.unread);
    assert!(!settled.pinned);
    assert!(settled.placed_by_user);

    // The legacy Done move un-settles it to Active.
    other
        .request(ClientRequest::SetThreadTab {
            thread_id: thread_id.clone(),
            tab: ThreadTab::Done,
            pinned: false,
        })
        .await
        .expect("done by hand");
    let (_, placed) = client.wait_for_tab(ThreadTab::Done).await;
    assert!(placed.placed_by_user);
    assert_eq!(
        placed.lifecycle.settled_override,
        Some(rein_protocol::SettledOverride::Active)
    );

    // Settled sticks.
    client
        .request(ClientRequest::SettleThread {
            thread_id: thread_id.clone(),
        })
        .await
        .expect("settle again");
    client.wait_for_tab(ThreadTab::Settled).await;

    let threads = client
        .request(ClientRequest::ListThreads {
            filter: ThreadFilter {
                tabs: vec![ThreadTab::Settled],
                ..ThreadFilter::default()
            },
        })
        .await
        .expect("list");
    match threads {
        ResponseBody::Threads { threads, .. } => {
            assert_eq!(threads.len(), 1);
            assert_eq!(threads[0].thread_id, thread_id);
            assert_eq!(threads[0].tab, ThreadTab::Settled);
            assert_eq!(threads[0].lifecycle.archived_at, None);
        }
        other => panic!("unexpected list response: {other:?}"),
    }

    // The archive and an unread mark over the same socket (ADR-274).
    let thread = || thread_id.clone();
    for (request, archived, unread) in [
        (
            ClientRequest::ArchiveThread {
                thread_id: thread(),
            },
            true,
            None,
        ),
        (
            ClientRequest::UnarchiveThread {
                thread_id: thread(),
            },
            false,
            None,
        ),
        (
            ClientRequest::VisitThread {
                thread_id: thread(),
            },
            false,
            Some(false),
        ),
        (
            ClientRequest::MarkThreadUnread {
                thread_id: thread(),
            },
            false,
            Some(true),
        ),
    ] {
        let sent = format!("{request:?}");
        client.request(request).await.expect("placement");
        let filter = ThreadFilter::default();
        let listed = client.request(ClientRequest::ListThreads { filter }).await;
        let Ok(ResponseBody::Threads { threads, .. }) = listed else {
            panic!("unexpected list response: {listed:?}");
        };
        assert_eq!(
            threads[0].lifecycle.archived_at.is_some(),
            archived,
            "{sent}"
        );
        if let Some(unread) = unread {
            assert_eq!(threads[0].unread, unread, "{sent}");
        }
    }

    daemon.stop().await;
}

#[tokio::test]
async fn a_local_replay_can_leave_summaries_out_and_ends_on_the_same_cursor() {
    // The loopback socket has no frame limit, so `GetThread` answers in one
    // piece through the manager's unpaged read (ADR-101).
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let summary = create_with_host(&mut client, host, "lean replay", HarnessKind::ClaudeCode).await;
    client.wait_for_turn_completed().await;
    // The ticker moves the finished thread to Done a moment later and journals
    // that summary. Waiting for it keeps the journal still between the two
    // reads below, which must see the same rows.
    client.wait_for_tab(ThreadTab::Done).await;

    let (full, full_next, full_more) = replay_once(&mut client, &summary.thread_id, false).await;
    let (lean, lean_next, lean_more) = replay_once(&mut client, &summary.thread_id, true).await;
    assert!(!full_more && !lean_more, "a local replay is one answer");
    assert!(
        full.iter()
            .any(|entry| matches!(entry.event, Event::ThreadUpserted(_))),
        "the ordinary replay carries summaries"
    );
    assert!(
        !lean
            .iter()
            .any(|entry| matches!(entry.event, Event::ThreadUpserted(_))),
        "the lean replay carries none"
    );
    let transcript: Vec<_> = full
        .into_iter()
        .filter(|entry| !matches!(entry.event, Event::ThreadUpserted(_)))
        .collect();
    assert_eq!(lean, transcript, "the same transcript, in order");
    assert_eq!(
        lean_next, full_next,
        "the cursor moves past the summaries left out"
    );

    daemon.stop().await;
}

/// One whole `GetThread` from the start: its events, cursor and `more`.
async fn replay_once(
    client: &mut Client,
    thread_id: &rein_protocol::ThreadId,
    skip_summaries: bool,
) -> (Vec<rein_protocol::SeqEvent>, u64, bool) {
    match client
        .request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: 0,
            skip_summaries,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .expect("get thread")
    {
        ResponseBody::Thread {
            events,
            next_seq,
            more,
            ..
        } => (events, next_seq, more),
        other => panic!("unexpected get response: {other:?}"),
    }
}

#[tokio::test]
async fn reconnecting_with_since_seq_replays_without_gaps() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let summary = create_with_host(&mut client, host, "replay me", HarnessKind::ClaudeCode).await;
    let thread_id = summary.thread_id.clone();

    let mut live_seqs = Vec::new();
    let mut saw_delta = false;
    loop {
        let (seq, event) = client.next_journal_event().await;
        live_seqs.push(seq);
        saw_delta |=
            matches!(&event, Event::MessageDelta { text, .. } if text.contains("replay me"));
        if matches!(event, Event::TurnCompleted { .. }) {
            break;
        }
    }
    assert!(saw_delta);
    assert!(
        live_seqs.windows(2).all(|pair| pair[0] < pair[1]),
        "live sequences must strictly increase: {live_seqs:?}"
    );
    let last_seq = *live_seqs.last().unwrap();
    drop(client);

    let mut resumed = Client::connect(&daemon).await;
    resumed.hello().await;

    let all = resumed
        .request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: 0,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .expect("get thread");
    let (next_seq, has_delta, has_completed) = match all {
        ResponseBody::Thread {
            events, next_seq, ..
        } => {
            // The replay response orders events by global sequence; verify the
            // content we care about is present.
            let has_delta = events.iter().any(|event| {
                matches!(&event.event, Event::MessageDelta { text, .. } if text.contains("replay me"))
            });
            let has_completed = events
                .iter()
                .any(|event| matches!(event.event, Event::TurnCompleted { .. }));
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event.event, Event::ThreadUpserted(_))),
                "the snapshot event must replay too"
            );
            (next_seq, has_delta, has_completed)
        }
        other => panic!("unexpected get response: {other:?}"),
    };
    assert!(has_delta, "the streamed delta must replay");
    assert!(has_completed, "the turn completion must replay");
    assert!(
        next_seq >= last_seq,
        "{next_seq} must cover the last live sequence {last_seq}"
    );

    let tail = resumed
        .request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: last_seq,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .expect("get thread tail");
    match tail {
        ResponseBody::Thread {
            events, next_seq, ..
        } => {
            // Nothing at or before `last_seq` may replay. Events after it (such
            // as the ticker's Done transition) may legitimately appear.
            assert!(
                !events.iter().any(|event| {
                    matches!(&event.event, Event::MessageDelta { text, .. } if text.contains("replay me"))
                }),
                "seen deltas must not replay"
            );
            assert!(
                !events
                    .iter()
                    .any(|event| matches!(event.event, Event::TurnCompleted { .. })),
                "the seen turn completion must not replay"
            );
            assert!(next_seq >= last_seq);
        }
        other => panic!("unexpected tail response: {other:?}"),
    }

    daemon.stop().await;
}

#[tokio::test]
async fn a_large_plain_replay_arrives_in_one_response() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let summary = create_with_host(&mut client, host, "first", HarnessKind::ClaudeCode).await;
    let thread_id = summary.thread_id.clone();
    client.wait_for_turn_completed().await;
    client.wait_for_tab(ThreadTab::Done).await;

    let large = "L".repeat(400 * 1024);
    client
        .request(ClientRequest::SendMessage {
            thread_id: thread_id.clone(),
            text: large.clone(),
            attachments: Vec::new(),
            steer: false,
            turn_id: None,
            client_message_id: None,
        })
        .await
        .expect("send");
    client.wait_for_turn_completed().await;
    client.wait_for_tab(ThreadTab::Done).await;
    drop(client);

    let mut resumed = Client::connect(&daemon).await;
    resumed.hello().await;
    let response = resumed
        .request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: 0,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .expect("get thread");
    let ResponseBody::Thread {
        events,
        next_seq,
        more,
        ..
    } = response
    else {
        panic!("unexpected get response: {response:?}");
    };
    assert!(!more, "a plain loopback replay is never paged");
    assert_eq!(
        next_seq,
        events.last().map(|event| event.seq).unwrap_or(0),
        "the cursor covers the last event"
    );
    let seqs: Vec<u64> = events.iter().map(|event| event.seq).collect();
    assert_eq!(
        seqs,
        (1..=next_seq).collect::<Vec<_>>(),
        "one response carries every event of the only thread"
    );
    assert!(
        events.iter().any(|event| matches!(
            &event.event,
            Event::ItemCompleted {
                item: Item::Message { text, .. },
                ..
            } if *text == large
        )),
        "the 400 KiB event arrives whole"
    );

    daemon.stop().await;
}

/// A host switched off in Connect reaches every connected client as a new
/// host list (ADR-057), without a reconnect or a `ListHosts` poll.
#[tokio::test]
async fn a_host_switch_pushes_the_new_host_list_to_connected_clients() {
    let daemon = boot().await;
    let inventory = daemon.hosts.clone().expect("boot keeps the inventory");
    let local = inventory.local_id();
    let own = inventory
        .client_summaries()
        .into_iter()
        .find(|host| host.host_id == local)
        .expect("the local host is listed");
    let name = own.name;
    // A daemon running inside WSL reports its own host as a distribution.
    let kind = if own.platform.starts_with("wsl:") {
        rein_protocol::MachineHostKind::Wsl
    } else {
        rein_protocol::MachineHostKind::Host
    };

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::Subscribe {
            watch_damaged_threads: None,
            since_boot_id: None,
            topics: vec![Topic::Hosts],
            since_seq: None,
            accepts_snapshot: false,
            thread_ids: None,
        })
        .await
        .expect("subscribe");

    let switch = |enabled: bool| {
        vec![rein_protocol::MachineHost {
            id: "connect-host-id".into(),
            name: name.clone(),
            kind,
            distro: None,
            enabled,
        }]
    };
    let listed = |event: &Event| match event {
        Event::HostsChanged { hosts, .. } => hosts
            .iter()
            .find(|host| host.host_id == local)
            .map(|host| host.enabled),
        _ => None,
    };

    assert!(inventory.apply_switches(&switch(false)));
    let (_, event) = client
        .wait_event(|event| listed(event) == Some(false))
        .await;
    // The daemon's own host stays listed, marked off, so the client hides it.
    assert_eq!(listed(&event), Some(false), "{event:?}");

    assert!(inventory.apply_switches(&switch(true)));
    let (_, event) = client.wait_event(|event| listed(event) == Some(true)).await;
    assert_eq!(listed(&event), Some(true), "{event:?}");

    daemon.stop().await;
}

/// Renaming the computer (ADR-141) reaches every connected client at once,
/// is in every later `hello`, survives a restart, and an empty name gives the
/// computer its host name again.
#[tokio::test]
async fn a_renamed_computer_is_named_so_on_every_client_and_after_a_restart() {
    let data_dir = tempfile::tempdir().expect("data");
    let boot = || {
        boot_at(
            data_dir.path().to_path_buf(),
            None,
            ThreadManagerOptions::default(),
            FakeHarness::new(),
            true,
            None,
            None,
        )
    };
    let computer_name = |hello: ResponseBody| match hello {
        ResponseBody::Hello { computer_name, .. } => computer_name,
        other => panic!("unexpected hello: {other:?}"),
    };
    let daemon = boot().await;
    let host_name = daemon
        .hosts
        .clone()
        .expect("boot keeps the inventory")
        .local_name()
        .to_owned();

    let mut watcher = Client::connect(&daemon).await;
    assert_eq!(
        computer_name(watcher.hello().await),
        Some(host_name.clone())
    );
    watcher
        .request(ClientRequest::Subscribe {
            watch_damaged_threads: None,
            since_boot_id: None,
            topics: vec![Topic::Hosts],
            since_seq: None,
            accepts_snapshot: false,
            thread_ids: None,
        })
        .await
        .expect("subscribe");

    let mut renamer = Client::connect(&daemon).await;
    renamer.hello().await;
    let answer = renamer
        .request(ClientRequest::SetComputerName {
            name: Some("  Big box ".into()),
        })
        .await
        .expect("rename");
    assert_eq!(
        answer,
        ResponseBody::ComputerName {
            name: "Big box".into(),
            custom: true
        }
    );
    let (_, event) = watcher
        .wait_event(|event| {
            matches!(event, Event::HostsChanged { computer_name: Some(name), .. } if name == "Big box")
        })
        .await;
    assert!(matches!(event, Event::HostsChanged { .. }));

    // A name too long for a sidebar is refused, and nothing changes.
    let refused = renamer
        .request(ClientRequest::SetComputerName {
            name: Some("x".repeat(rein_protocol::COMPUTER_NAME_MAX_CHARS + 1)),
        })
        .await;
    assert!(refused.is_err(), "{refused:?}");

    daemon.stop().await;
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    assert_eq!(computer_name(client.hello().await), Some("Big box".into()));

    let answer = client
        .request(ClientRequest::SetComputerName { name: None })
        .await
        .expect("clear");
    assert_eq!(
        answer,
        ResponseBody::ComputerName {
            name: host_name.clone(),
            custom: false
        }
    );
    let mut later = Client::connect(&daemon).await;
    assert_eq!(computer_name(later.hello().await), Some(host_name));
    daemon.stop().await;
}

#[tokio::test]
async fn hello_names_the_journal_every_connection_resumes_against() {
    let daemon = boot().await;
    let journal_of = |hello: ResponseBody| match hello {
        ResponseBody::Hello { journal_id, .. } => journal_id,
        other => panic!("unexpected hello: {other:?}"),
    };

    let mut first = Client::connect(&daemon).await;
    let id = journal_of(first.hello().await).expect("a journal id");
    assert!(id.starts_with("jrn_"), "{id}");
    // Another connection to the same daemon names the same journal, so a
    // cursor saved from one is valid on the other.
    let mut second = Client::connect(&daemon).await;
    assert_eq!(
        journal_of(second.hello().await).as_deref(),
        Some(id.as_str())
    );

    daemon.stop().await;
}

/// Wire budget (ADR-114): a connection that follows no thread gets another
/// thread's turn as its start, end and summaries, never its transcript detail,
/// and a watermark moves its cursor past what was left out.
#[tokio::test]
async fn a_connection_that_follows_other_threads_gets_no_transcript_detail() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;

    let mut quiet = Client::connect(&daemon).await;
    match quiet.hello().await {
        ResponseBody::Hello { thread_watch, .. } => assert!(thread_watch, "this daemon filters"),
        other => panic!("unexpected hello: {other:?}"),
    }
    assert!(matches!(
        quiet
            .request(ClientRequest::WatchThreads {
                thread_ids: Vec::new()
            })
            .await,
        Ok(ResponseBody::Ack)
    ));

    let mut busy = Client::connect(&daemon).await;
    busy.hello().await;
    let summary = create_with_host(
        &mut busy,
        host,
        "stream into another thread",
        HarnessKind::ClaudeCode,
    )
    .await;
    let (detail_seq, _) = busy
        .wait_event(|event| matches!(event, Event::MessageDelta { .. }))
        .await;
    busy.wait_for_turn_completed().await;

    // The client's cursor is the highest sequence any frame carried: an
    // event's or a watermark's. Once the turn has ended it is past the detail
    // that was left out, so a resume replays none of it.
    let mut kinds = Vec::new();
    let mut watermarks = 0_usize;
    let mut cursor = 0_u64;
    let mut detail_bytes = 0_usize;
    tokio::time::timeout(EVENT_TIMEOUT, async {
        loop {
            let frame = quiet.read_frame().await;
            match &frame {
                ServerFrame::Event { seq, event } => {
                    cursor = cursor.max(*seq);
                    let kind = match event {
                        Event::MessageDelta { .. }
                        | Event::ItemCompleted { .. }
                        | Event::ToolCall { .. }
                        | Event::Plan { .. } => {
                            detail_bytes += serde_json::to_string(&frame).unwrap().len();
                            "detail"
                        }
                        Event::TurnStarted { .. } => "turn_started",
                        Event::TurnCompleted { .. } => "turn_completed",
                        Event::ThreadUpserted(_) => "summary",
                        _ => "other",
                    };
                    kinds.push(kind);
                    if kind == "turn_completed" {
                        break;
                    }
                }
                ServerFrame::Watermark { seq } => {
                    watermarks += 1;
                    cursor = cursor.max(*seq);
                }
                _ => {}
            }
        }
    })
    .await
    .expect("the quiet connection hears the turn end");

    assert_eq!(
        detail_bytes, 0,
        "no transcript detail reached it: {kinds:?}"
    );
    assert!(kinds.contains(&"turn_started"), "{kinds:?}");
    assert!(kinds.contains(&"summary"), "{kinds:?}");
    assert!(watermarks >= 1, "a watermark stood in for the detail");
    assert!(
        cursor > detail_seq,
        "the cursor passed the detail it never got"
    );

    // Following the thread brings its detail back, and `GetThread` still
    // returns its whole transcript.
    quiet
        .request(ClientRequest::WatchThreads {
            thread_ids: vec![summary.thread_id.clone()],
        })
        .await
        .unwrap();
    match quiet
        .request(ClientRequest::GetThread {
            thread_id: summary.thread_id.clone(),
            since_seq: 0,
            skip_summaries: true,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .unwrap()
    {
        ResponseBody::Thread { events, .. } => assert!(
            events
                .iter()
                .any(|event| matches!(event.event, Event::MessageDelta { .. }))
        ),
        other => panic!("unexpected thread: {other:?}"),
    }
    busy.request(ClientRequest::SendMessage {
        thread_id: summary.thread_id.clone(),
        text: "again".to_owned(),
        attachments: Vec::new(),
        steer: false,
        turn_id: None,
        client_message_id: None,
    })
    .await
    .unwrap();
    quiet
        .wait_event(|event| matches!(event, Event::MessageDelta { .. }))
        .await;

    daemon.stop().await;
}

#[tokio::test]
async fn subscribe_answers_with_the_journal_head_it_served() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let first = client
        .request(ClientRequest::Subscribe {
            watch_damaged_threads: None,
            since_boot_id: None,
            topics: vec![Topic::All],
            since_seq: None,
            accepts_snapshot: false,
            thread_ids: None,
        })
        .await
        .expect("subscribe");
    let ResponseBody::Subscribed { replay_through, .. } = first else {
        panic!("subscribe must name its replay boundary: {first:?}");
    };

    // A first connect starts at the live edge: everything the new thread emits
    // after the subscribe answer is above the boundary the daemon named.
    create_with_host(&mut client, host, "boundary", HarnessKind::ClaudeCode).await;
    let mut reached = replay_through;
    let last_seq = loop {
        let (seq, event) = client.next_journal_event().await;
        assert!(
            seq > reached,
            "live sequence {seq} must be above {reached}; the served head is {replay_through}"
        );
        reached = seq;
        if matches!(event, Event::TurnCompleted { .. }) {
            break seq;
        }
    };
    drop(client);

    let mut resumed = Client::connect(&daemon).await;
    resumed.hello().await;
    let replay = resumed
        .request(ClientRequest::Subscribe {
            watch_damaged_threads: None,
            since_boot_id: None,
            topics: vec![Topic::All],
            since_seq: Some(last_seq),
            accepts_snapshot: false,
            thread_ids: None,
        })
        .await
        .expect("resubscribe");
    let ResponseBody::Subscribed { replay_through, .. } = replay else {
        panic!("resubscribe must name its replay boundary: {replay:?}");
    };
    assert!(
        replay_through >= last_seq,
        "the boundary {replay_through} must cover the cursor {last_seq}"
    );

    daemon.stop().await;
}

/// Wire budget (ADR-114, T3's idle resume is 200 B): a client that resumes
/// at the journal head after an idle spell gets its subscribe answer and no
/// history, in one small frame.
#[tokio::test]
async fn an_idle_resume_costs_one_small_answer() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    create_with_host(&mut client, host, "go idle", HarnessKind::ClaudeCode).await;
    client.wait_for_turn_completed().await;
    client.wait_for_tab(ThreadTab::Done).await;
    let ResponseBody::Subscribed { replay_through, .. } = client
        .request(ClientRequest::Subscribe {
            watch_damaged_threads: None,
            since_boot_id: None,
            topics: vec![Topic::All],
            since_seq: None,
            accepts_snapshot: true,
            thread_ids: None,
        })
        .await
        .expect("subscribe")
    else {
        panic!("subscribe must name its head");
    };
    drop(client);

    let mut resumed = Client::connect(&daemon).await;
    resumed.hello().await;
    let id = resumed
        .send(ClientRequest::Subscribe {
            watch_damaged_threads: None,
            since_boot_id: None,
            topics: vec![Topic::All],
            since_seq: Some(replay_through),
            accepts_snapshot: true,
            thread_ids: None,
        })
        .await;
    let mut bytes = 0_usize;
    let mut journal_frames = 0_usize;
    loop {
        let message = tokio::time::timeout(FRAME_TIMEOUT, resumed.ws.next())
            .await
            .expect("timed out waiting for a frame")
            .expect("socket closed")
            .expect("websocket error");
        let Message::Text(text) = message else {
            continue;
        };
        let frame: ServerFrame = serde_json::from_str(&text).expect("parse ServerFrame");
        match frame {
            ServerFrame::Response { id: answered, .. } if answered == id => {
                bytes += text.len();
                break;
            }
            ServerFrame::Event { .. } | ServerFrame::Watermark { .. } => {
                bytes += text.len();
                journal_frames += 1;
            }
            _ => {}
        }
    }
    assert_eq!(journal_frames, 0, "nothing happened since the cursor");
    assert!(bytes <= 200, "an idle resume cost {bytes} bytes");

    daemon.stop().await;
}

#[tokio::test]
async fn send_message_starts_a_new_turn_and_keeps_a_pin() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let summary = create_with_host(&mut client, host, "first", HarnessKind::ClaudeCode).await;
    let thread_id = summary.thread_id.clone();
    client.wait_for_turn_completed().await;
    client.wait_for_tab(ThreadTab::Done).await;

    client
        .request(ClientRequest::SetThreadTab {
            thread_id: thread_id.clone(),
            tab: ThreadTab::Working,
            pinned: true,
        })
        .await
        .expect("pin");
    let (_, event) = client
        .wait_event(|event| matches!(event, Event::ThreadUpserted(summary) if summary.pinned))
        .await;
    let Event::ThreadUpserted(pinned) = event else {
        unreachable!()
    };
    assert_eq!(pinned.lifecycle.section, Some(ThreadSection::Pinned));

    client
        .request(ClientRequest::SendMessage {
            thread_id: thread_id.clone(),
            text: "second".into(),
            attachments: Vec::new(),
            steer: false,
            turn_id: None,
            client_message_id: None,
        })
        .await
        .expect("send");

    let (_, event) = client
        .wait_event(
            |event| matches!(event, Event::MessageDelta { text, .. } if text == "echo: second"),
        )
        .await;
    assert!(matches!(event, Event::MessageDelta { .. }));
    let (_, summary) = client.wait_for_tab(ThreadTab::Working).await;
    assert!(summary.pinned, "a pin is durable across turns (ADR-056)");
    assert_eq!(summary.lifecycle.section, Some(ThreadSection::Pinned));
    let (_, status) = client.wait_for_turn_completed().await;
    assert_eq!(status, TurnStatus::Completed);

    daemon.stop().await;
}

/// The wire request copies a finished turn and answers with the new thread,
/// leaving the source row alone.
#[tokio::test]
async fn fork_thread_returns_the_new_thread_with_its_lineage() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let summary = create_with_host(&mut client, host, "first", HarnessKind::ClaudeCode).await;
    let thread_id = summary.thread_id.clone();
    client.wait_for_turn_completed().await;
    client.wait_for_tab(ThreadTab::Done).await;

    let ResponseBody::Thread { events, .. } = client
        .request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: 0,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .expect("read the source")
    else {
        panic!("expected a thread replay");
    };
    let turn_id = events
        .iter()
        .find_map(|seq_event| match &seq_event.event {
            Event::ItemCompleted {
                turn_id,
                item: rein_protocol::Item::Message { role, .. },
                ..
            } if *role == rein_protocol::MessageRole::User => Some(turn_id.clone()),
            _ => None,
        })
        .expect("the first turn");

    let fork = client
        .request(ClientRequest::ForkThread {
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
        })
        .await
        .expect("fork");
    let ResponseBody::ThreadForked {
        thread_id: fork_id,
        summary: fork_summary,
    } = fork
    else {
        panic!("expected a fork response: {fork:?}");
    };
    assert_eq!(fork_summary.title, format!("{} (fork)", summary.title));
    assert_eq!(
        fork_summary.forked_from,
        Some(rein_protocol::ForkRef {
            thread_id: thread_id.clone(),
            turn_id,
        })
    );
    assert_eq!(fork_summary.workspace_path, summary.workspace_path);

    let source = client
        .request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: 0,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .expect("read the source again");
    let ResponseBody::Thread {
        summary: source_summary,
        ..
    } = source
    else {
        panic!("expected the source thread");
    };
    assert_eq!(source_summary.title, summary.title);
    assert!(source_summary.forked_from.is_none());
    assert_ne!(fork_id, thread_id);

    daemon.stop().await;
}

#[tokio::test]
async fn a_finished_turn_leaves_its_tokens_and_context_in_the_summary() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let created = create_with_host(&mut client, host, "count me", HarnessKind::ClaudeCode).await;
    client.wait_for_turn_completed().await;

    let summary = thread_summary(&mut client, &created.thread_id).await;
    // The fake reports one request: what it billed is what the context holds.
    assert!(summary.usage.output_tokens > 0, "{summary:?}");
    let used = summary.usage.input_tokens + summary.usage.output_tokens;
    assert_eq!(summary.context_tokens, Some(used));
    assert_eq!(
        summary.context_window,
        Some(rein_harness::FAKE_CONTEXT_WINDOW)
    );
    assert_eq!(
        summary.context_fill_percent,
        rein_protocol::context_fill_percent(Some(used), Some(rein_harness::FAKE_CONTEXT_WINDOW))
    );

    daemon.stop().await;
}

/// The context reading is written with the row, so a finished thread keeps
/// its meter after the daemon restarts (it used to come back empty until the
/// next request).
#[tokio::test]
async fn a_finished_thread_keeps_its_context_meter_across_a_restart() {
    let data_dir = tempfile::tempdir().expect("data");
    let boot = || {
        boot_at(
            data_dir.path().to_path_buf(),
            None,
            ThreadManagerOptions::default(),
            FakeHarness::new(),
            true,
            None,
            None,
        )
    };
    let first = boot().await;
    let host = host_id_for(&first).await;
    let mut client = Client::connect(&first).await;
    client.hello().await;
    let created = create_with_host(&mut client, host, "remember me", HarnessKind::ClaudeCode).await;
    client.wait_for_turn_completed().await;
    let before = thread_summary(&mut client, &created.thread_id).await;
    assert!(before.context_tokens.is_some(), "{before:?}");
    drop(client);
    first.stop().await;

    let second = boot().await;
    let mut client = Client::connect(&second).await;
    client.hello().await;
    let after = thread_summary(&mut client, &created.thread_id).await;
    assert_eq!(after.context_tokens, before.context_tokens);
    assert_eq!(
        after.context_window,
        Some(rein_harness::FAKE_CONTEXT_WINDOW)
    );
    assert_eq!(after.context_fill_percent, before.context_fill_percent);
    second.stop().await;
}

#[tokio::test]
async fn auto_settle_settles_an_idle_thread_after_seven_days_backdated() {
    let clock = ManualClock::new();
    let options = clocked_options(
        &clock,
        LifecycleSettings::default()
            .with_working_exit_grace(chrono::TimeDelta::seconds(1))
            .with_stale_bypass(chrono::TimeDelta::seconds(60)),
    );
    let daemon = boot_with(options, FakeHarness::new()).await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let created = create_with_host(&mut client, host, "settle me", HarnessKind::ClaudeCode).await;
    client.wait_for_turn_completed().await;

    // Cross the post-turn grace: the thread is Active (the legacy Done tab).
    clock.advance(chrono::TimeDelta::seconds(1) + chrono::TimeDelta::milliseconds(1));
    let (_, active) = client.wait_for_tab(ThreadTab::Done).await;
    assert_eq!(active.lifecycle.section, Some(ThreadSection::Active));
    let completed_at = active
        .lifecycle
        .last_turn_completed_at
        .expect("the turn's completion is in the summary");

    // Just under seven days of inactivity: still Active, even after a sweep.
    clock.advance(chrono::TimeDelta::days(7) - chrono::TimeDelta::seconds(10));
    tokio::time::sleep(Duration::from_millis(200)).await;
    let summary = thread_summary(&mut client, &created.thread_id).await;
    assert_eq!(summary.lifecycle.settled_override, None, "{summary:?}");

    // Past seven days the sweep settles it, dated to when it went quiet.
    clock.advance(chrono::TimeDelta::seconds(70));
    let (_, settled) = client.wait_for_tab(ThreadTab::Settled).await;
    assert_eq!(settled.lifecycle.section, Some(ThreadSection::Settled));
    assert_eq!(settled.lifecycle.settled_at, Some(completed_at));
    assert!(!settled.placed_by_user, "the sweep is not a person's move");

    daemon.stop().await;
}

#[tokio::test]
async fn snooze_hides_a_thread_and_the_ticker_wakes_it() {
    let clock = ManualClock::new();
    let options = clocked_options(
        &clock,
        LifecycleSettings::default()
            .with_working_exit_grace(chrono::TimeDelta::seconds(1))
            .with_stale_bypass(chrono::TimeDelta::seconds(60)),
    );
    let daemon = boot_with(options, FakeHarness::new()).await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let summary = create_with_host(&mut client, host, "snooze me", HarnessKind::ClaudeCode).await;
    let thread_id = summary.thread_id.clone();
    client.wait_for_turn_completed().await;
    clock.advance(chrono::TimeDelta::seconds(1) + chrono::TimeDelta::milliseconds(1));
    client.wait_for_tab(ThreadTab::Done).await;

    let until = clock.now() + chrono::TimeDelta::seconds(5);
    client
        .request(ClientRequest::Snooze {
            thread_id: thread_id.clone(),
            until: Some(until),
            placement: None,
        })
        .await
        .expect("snooze");

    let (_, snoozed_event) = client
        .wait_event(|event| {
            matches!(event, Event::ThreadUpserted(summary) if summary.snoozed_until.is_some())
        })
        .await;
    match snoozed_event {
        Event::ThreadUpserted(summary) => assert!(summary.snoozed_until.is_some()),
        _ => unreachable!(),
    }

    let listed = client
        .request(ClientRequest::ListThreads {
            filter: ThreadFilter::default(),
        })
        .await
        .expect("list");
    match listed {
        ResponseBody::Threads { threads, .. } => {
            assert!(
                threads.iter().all(|thread| thread.thread_id != thread_id),
                "a snoozed thread is outside the three tabs by default"
            );
        }
        other => panic!("unexpected list response: {other:?}"),
    }

    // The ticker clears the snooze when it expires and re-emits the row. Time
    // only moves here, so the row above cannot expire before it is read.
    clock.advance(chrono::TimeDelta::seconds(6));
    client
        .wait_event(|event| {
            matches!(event, Event::ThreadUpserted(summary) if summary.snoozed_until.is_none())
        })
        .await;

    daemon.stop().await;
}

#[tokio::test]
async fn unimplemented_requests_and_bad_hello_have_clear_errors() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;

    let error = client
        .request(ClientRequest::McpList)
        .await
        .expect_err("requests before Hello are rejected");
    assert_eq!(error.code, ProtoErrorCode::Unauthorized);

    client.hello().await;

    // MCP list is implemented in phase 4 and starts empty. Real coverage of
    // the MCP operations lives in `tests/integration/mcp.rs`.
    match client.request(ClientRequest::McpList).await.expect("list") {
        ResponseBody::McpServers { servers } => assert!(servers.is_empty()),
        other => panic!("unexpected MCP response: {other:?}"),
    }

    // A fresh connection with a newer protocol major is rejected and stays
    // unauthenticated for later requests.
    let mut future = Client::connect(&daemon).await;
    let error = future
        .request(ClientRequest::Hello {
            protocol_version: 99,
            device: device(),
        })
        .await
        .expect_err("version 99 must be rejected");
    assert_eq!(error.code, ProtoErrorCode::Unsupported);
    assert!(error.message.contains("99"));
    let error = future
        .request(ClientRequest::ListHosts)
        .await
        .expect_err("Hello was rejected");
    assert_eq!(error.code, ProtoErrorCode::Unauthorized);

    daemon.stop().await;
}

#[tokio::test]
async fn get_thread_reports_not_found_and_binary_frames_are_rejected() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let error = client
        .request(ClientRequest::GetThread {
            thread_id: ThreadId::new("th_missing"),
            since_seq: 0,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .expect_err("missing thread");
    assert_eq!(error.code, ProtoErrorCode::NotFound);

    let bytes =
        rein_protocol::BinaryFrame::new(rein_protocol::BinaryKind::PtyOutput, 1, 1).encode();
    client.send_binary(bytes).await;
    let (_, event) = client
        .wait_event(|event| matches!(event, Event::Error { .. }))
        .await;
    match event {
        Event::Error { message, .. } => assert!(message.contains("not accepted from clients")),
        _ => unreachable!(),
    }

    // Malformed JSON gets an InvalidRequest response rather than killing the
    // connection.
    client.send_raw("{not json").await;
    let mut invalid = None;
    for _ in 0..4 {
        match client.read_frame().await {
            ServerFrame::Response {
                result: Err(error), ..
            } if error.code == ProtoErrorCode::InvalidRequest => {
                invalid = Some(error);
                break;
            }
            _ => continue,
        }
    }
    assert!(invalid.is_some());

    daemon.stop().await;
}

#[tokio::test]
async fn approvals_are_answered_through_the_stream() {
    use rein_harness::HarnessEvent;
    use rein_protocol::{ApprovalKind, ApprovalOption};

    let ask = |approval_id: &str, native_subagent: Option<&str>| HarnessEvent::ApprovalRequested {
        approval_id: approval_id.into(),
        kind: ApprovalKind::Command,
        prompt: "Run `git status`?".into(),
        options: vec![ApprovalOption {
            id: "go".into(),
            label: "Go".into(),
            decision: None,
        }],
        native_subagent: native_subagent.map(str::to_owned),
        questions: Vec::new(),
    };
    // The main agent asks, one of Claude's background subagents asks, and
    // the main turn completes while both are still up.
    let script = vec![
        ask("appr_main", None),
        ask("appr_sub", Some("task_1")),
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Default::default(),
        },
    ];
    let (harness, answers) = FakeHarness::with_events(script).with_approval_answers();
    let daemon = boot_with(
        ThreadManagerOptions {
            settings: LifecycleSettings::default()
                .with_working_exit_grace(chrono::TimeDelta::milliseconds(30)),
            tick_interval: Duration::from_millis(20),
            clock: None,
        },
        harness,
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    // A scripted session emits both approvals and the completion
    // immediately, so the turn may already be complete by the time the
    // response arrives.
    let summary = create_with_host(&mut client, host, "approve me", HarnessKind::ClaudeCode).await;
    let thread_id = summary.thread_id;

    let mut asked = Vec::new();
    let mut resolved = Vec::new();
    loop {
        let (_, event) = client.next_event().await;
        match event {
            Event::ApprovalRequested {
                approval_id,
                prompt,
                native_subagent,
                ..
            } => {
                // The harness's own id is private; the client answers the
                // cue the daemon minted for it.
                assert!(approval_id.starts_with("ap_"), "{approval_id}");
                assert!(prompt.contains("git status"));
                asked.push((approval_id, native_subagent));
            }
            Event::ApprovalResolved { approval_id, .. } => resolved.push(approval_id),
            Event::TurnCompleted { .. } => break,
            _ => {}
        }
    }
    let [(main_cue, None), (sub_cue, Some(task))] = asked.as_slice() else {
        panic!("both approvals were raised in order: {asked:?}");
    };
    assert_eq!(task, "task_1");

    // The main agent's own request ended with its turn (ADR-196): its card
    // came down in the settlement, it cannot be answered any more, and the
    // agent was refused instead of being left waiting.
    assert_eq!(resolved, vec![main_cue.clone()]);
    let gone = client
        .request(ClientRequest::RespondApproval {
            thread_id: thread_id.clone(),
            approval_id: main_cue.clone(),
            decision: ApprovalDecision::Approve,
            option_id: None,
        })
        .await
        .expect_err("the settled turn's approval is gone");
    assert_eq!(gone.code, ProtoErrorCode::NotFound, "{gone:?}");

    // The subagent still runs on the live session and is still waiting: its
    // request outlives the main turn and is answered through the stream.
    client
        .request(ClientRequest::RespondApproval {
            thread_id,
            approval_id: sub_cue.clone(),
            decision: ApprovalDecision::Approve,
            option_id: None,
        })
        .await
        .expect("respond to the subagent's approval");

    let deadline = tokio::time::Instant::now() + EVENT_TIMEOUT;
    loop {
        let seen: Vec<(String, ApprovalDecision)> = answers
            .get()
            .into_iter()
            .map(|(provider_id, decision, _)| (provider_id, decision))
            .collect();
        if seen.len() >= 2 {
            assert!(
                seen.contains(&("appr_main".to_owned(), ApprovalDecision::Deny)),
                "{seen:?}"
            );
            assert!(
                seen.contains(&("appr_sub".to_owned(), ApprovalDecision::Approve)),
                "{seen:?}"
            );
            break;
        }
        assert!(
            tokio::time::Instant::now() < deadline,
            "both answers reached the session: {seen:?}"
        );
        tokio::time::sleep(Duration::from_millis(10)).await;
    }

    daemon.stop().await;
}

#[tokio::test]
async fn subscribe_without_threads_suppresses_thread_events() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::Subscribe {
            watch_damaged_threads: None,
            since_boot_id: None,
            topics: vec![Topic::Usage],
            since_seq: None,
            accepts_snapshot: false,
            thread_ids: None,
        })
        .await
        .expect("subscribe");

    // Create a thread from a second connection; the first should not receive
    // thread events after narrowing its subscription.
    let mut creator = Client::connect(&daemon).await;
    creator.hello().await;
    create_with_host(&mut creator, host, "subscribed", HarnessKind::ClaudeCode).await;

    let quiet = tokio::time::timeout(Duration::from_millis(300), client.next_event()).await;
    assert!(
        quiet.is_err(),
        "a Usage-only subscription must not receive thread events, got {quiet:?}"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn list_threads_filters_by_tab_and_search() {
    // Keep both turns running for the whole test. The default harness echoes
    // and completes immediately, so a thread only stays in Working for the
    // 80ms exit grace; under load the two creates could outlast it and the
    // tab filter then legitimately saw Done rows. An empty script pins the
    // phase at Running, making the tab assertion independent of wall time.
    let daemon = boot_with(
        ThreadManagerOptions {
            settings: LifecycleSettings::default()
                .with_working_exit_grace(chrono::TimeDelta::milliseconds(80))
                .with_stale_bypass(chrono::TimeDelta::seconds(60)),
            tick_interval: Duration::from_millis(20),
            clock: None,
        },
        FakeHarness::with_events(Vec::new()),
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let first = create_with_host(
        &mut client,
        host.clone(),
        "alpha task",
        HarnessKind::ClaudeCode,
    )
    .await;
    let second = create_with_host(&mut client, host, "beta task", HarnessKind::ClaudeCode).await;

    let by_search = client
        .request(ClientRequest::ListThreads {
            filter: ThreadFilter {
                search: Some("alpha".into()),
                ..ThreadFilter::default()
            },
        })
        .await
        .expect("list by search");
    match by_search {
        ResponseBody::Threads { threads, .. } => {
            assert_eq!(threads.len(), 1);
            assert_eq!(threads[0].thread_id, first.thread_id);
        }
        other => panic!("unexpected list response: {other:?}"),
    }

    let by_tab = client
        .request(ClientRequest::ListThreads {
            filter: ThreadFilter {
                tabs: vec![ThreadTab::Working],
                ..ThreadFilter::default()
            },
        })
        .await
        .expect("list working");
    match by_tab {
        ResponseBody::Threads { threads, .. } => {
            assert!(
                threads
                    .iter()
                    .any(|thread| thread.thread_id == first.thread_id)
            );
            assert!(
                threads
                    .iter()
                    .any(|thread| thread.thread_id == second.thread_id)
            );
        }
        other => panic!("unexpected list response: {other:?}"),
    }

    daemon.stop().await;
}

fn start_request(host: HostId, prompt: &str, start_id: &str) -> ClientRequest {
    ClientRequest::CreateThread {
        host,
        harness: HarnessKind::ClaudeCode,
        agent_id: None,
        workspace_path: "/tmp/rein-workspace".into(),
        model: "fake-model".into(),
        prompt: prompt.into(),
        attachments: Vec::new(),
        runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
        reasoning_effort: None,
        fast: false,
        worktree: None,
        start_from_origin: false,
        chat: false,
        start_id: Some(start_id.into()),
        group: None,
    }
}

fn created(
    response: Result<ResponseBody, ProtoError>,
) -> (ThreadId, String, rein_protocol::ThreadSummary) {
    match response.expect("create thread") {
        ResponseBody::ThreadCreated {
            thread_id,
            turn_id,
            summary,
        } => (thread_id, turn_id.as_str().to_owned(), summary),
        other => panic!("unexpected CreateThread response: {other:?}"),
    }
}

/// One start id makes one thread (ADR-062): the same `create_thread` sent
/// while the first is running, after it finished, or after a daemon restart
/// answers with the thread the first one made.
#[tokio::test]
async fn a_resent_start_id_never_makes_a_second_thread() {
    let dir = tempfile::tempdir().expect("tempdir");
    let boot = |dir: &tempfile::TempDir| {
        boot_at(
            dir.path().to_path_buf(),
            None,
            ThreadManagerOptions::default(),
            FakeHarness::new(),
            false,
            None,
            None,
        )
    };
    let daemon = boot(&dir).await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    // Sent twice before either answer: the second joins the first.
    let first = client
        .send(start_request(host.clone(), "one draft", "start-a"))
        .await;
    let second = client
        .send(start_request(host.clone(), "one draft", "start-a"))
        .await;
    // Both answer from their own tasks, in either order.
    let mut answers = client.responses(&[first, second]).await.into_iter();
    let (thread_a, turn_a, summary_a) = created(answers.next().expect("first answer"));
    let (thread_b, turn_b, _) = created(answers.next().expect("second answer"));
    assert_eq!(
        thread_a, thread_b,
        "a concurrent resend joins the running start"
    );
    assert_eq!(turn_a, turn_b);
    assert_eq!(summary_a.start_id.as_deref(), Some("start-a"));

    // Sent again after it finished, from another connection (a reconnect).
    let mut reconnected = Client::connect(&daemon).await;
    reconnected.hello().await;
    let (thread_c, turn_c, summary_c) = created(
        reconnected
            .request(start_request(host.clone(), "one draft", "start-a"))
            .await,
    );
    assert_eq!(
        thread_c, thread_a,
        "a finished start answers with its thread"
    );
    assert_eq!(turn_c, turn_a);
    assert_eq!(summary_c.start_id.as_deref(), Some("start-a"));

    // A different start id is a different thread.
    let (other, _, _) = created(
        reconnected
            .request(start_request(host.clone(), "another draft", "start-b"))
            .await,
    );
    assert_ne!(other, thread_a);

    // An id the daemon cannot use is refused, and nothing is created.
    let refused = reconnected
        .request(start_request(host.clone(), "bad id", "has spaces"))
        .await
        .expect_err("a start id with spaces is refused");
    assert_eq!(refused.code, ProtoErrorCode::InvalidRequest);

    let count = |response: ResponseBody| match response {
        ResponseBody::Threads { threads, .. } => threads.len(),
        other => panic!("unexpected ListThreads response: {other:?}"),
    };
    let listed = reconnected
        .request(ClientRequest::ListThreads {
            filter: ThreadFilter::default(),
        })
        .await
        .expect("list threads");
    assert_eq!(count(listed), 2);
    drop(client);
    drop(reconnected);
    daemon.stop().await;

    // After a restart the registry is empty; the journal still knows.
    let daemon = boot(&dir).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let (thread_d, turn_d, summary_d) = created(
        client
            .request(start_request(host, "one draft", "start-a"))
            .await,
    );
    assert_eq!(thread_d, thread_a, "a restart does not forget a start");
    assert_eq!(turn_d, turn_a, "the replay names the first prompt's turn");
    assert_eq!(summary_d.start_id.as_deref(), Some("start-a"));
    let listed = client
        .request(ClientRequest::ListThreads {
            filter: ThreadFilter::default(),
        })
        .await
        .expect("list threads");
    assert_eq!(count(listed), 2);
    daemon.stop().await;
}

#[tokio::test]
async fn restored_threads_replay_after_a_daemon_restart() {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    };
    let options = ThreadManagerOptions {
        settings: LifecycleSettings::default()
            .with_working_exit_grace(chrono::TimeDelta::milliseconds(40)),
        tick_interval: Duration::from_millis(20),
        clock: None,
    };

    let daemon = DaemonBuilder::new(config.clone())
        // Titles never spawn the machine's own Claude Code.
        .without_title_agents()
        .with_harness(Arc::new(FakeHarness::new()))
        .with_lifecycle(options.clone())
        .build()
        .await
        .expect("first daemon");
    let token = TokenStore::new(dir.path()).load().unwrap().unwrap();
    let bound = daemon.bind().await.expect("bind");
    let addr = bound.local_addr();
    let (shutdown, rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        bound
            .serve(async move {
                let _ = rx.await;
            })
            .await
    });
    let first_daemon = TestDaemon {
        addr,
        token,
        _dir: None,
        shutdown: Some(shutdown),
        task,
        hosts: None,
        installs: None,
    };

    let host = host_id_for(&first_daemon).await;
    let mut client = Client::connect(&first_daemon).await;
    client.hello().await;
    let summary = create_with_host(&mut client, host, "persist me", HarnessKind::ClaudeCode).await;
    let thread_id = summary.thread_id;
    client.wait_for_turn_completed().await;
    first_daemon.stop().await;

    // Reboot against the same data directory.
    let rebooted = DaemonBuilder::new(config)
        // Titles never spawn the machine's own Claude Code.
        .without_title_agents()
        .with_harness(Arc::new(FakeHarness::new()))
        .with_lifecycle(options)
        .build()
        .await
        .expect("second daemon");
    let token = TokenStore::new(dir.path()).load().unwrap().unwrap();
    let bound = rebooted.bind().await.expect("bind again");
    let addr = bound.local_addr();
    let (shutdown, rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        bound
            .serve(async move {
                let _ = rx.await;
            })
            .await
    });
    let second_daemon = TestDaemon {
        addr,
        token,
        _dir: None,
        shutdown: Some(shutdown),
        task,
        hosts: None,
        installs: None,
    };

    let mut client = Client::connect(&second_daemon).await;
    client.hello().await;
    let listed = client
        .request(ClientRequest::ListThreads {
            filter: ThreadFilter::default(),
        })
        .await
        .expect("list after restart");
    match listed {
        ResponseBody::Threads { threads, .. } => {
            assert_eq!(threads.len(), 1);
            assert_eq!(threads[0].thread_id, thread_id);
        }
        other => panic!("unexpected list response: {other:?}"),
    }

    let replayed = client
        .request(ClientRequest::GetThread {
            thread_id,
            since_seq: 0,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .expect("replay after restart");
    match replayed {
        ResponseBody::Thread { events, .. } => {
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event.event, Event::MessageDelta { .. }))
            );
            assert!(
                events
                    .iter()
                    .any(|event| matches!(event.event, Event::TurnCompleted { .. }))
            );
        }
        other => panic!("unexpected get response: {other:?}"),
    }

    second_daemon.stop().await;
    // Keep the original tempdir alive until both daemons have stopped.
    drop(dir);
}

#[tokio::test]
async fn create_and_send_report_durable_ids_and_a_non_git_workspace_is_refused_for_a_worktree() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let plain = tempfile::tempdir().expect("plain folder");
    let error = client
        .request(ClientRequest::CreateThread {
            host: host.clone(),
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: plain.path().to_string_lossy().into_owned(),
            model: "fake-model".into(),
            prompt: "needs a worktree".into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::FullAccess,
            reasoning_effort: None,
            fast: false,
            worktree: Some(rein_protocol::WorktreeRequest::Generated(true)),
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect_err("a folder that is not a repository has no worktree");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(error.message.contains("not a git repository"), "{error:?}");

    let created = client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: "/tmp/rein-workspace".into(),
            model: "fake-model".into(),
            prompt: "report ids".into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::FullAccess,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread");
    let (thread_id, first_turn_id) = match created {
        ResponseBody::ThreadCreated {
            thread_id,
            turn_id,
            summary,
        } => {
            assert_eq!(summary.thread_id, thread_id);
            (thread_id, turn_id)
        }
        other => panic!("unexpected create response: {other:?}"),
    };

    client.wait_for_turn_completed().await;

    let accepted = client
        .request(ClientRequest::SendMessage {
            thread_id: thread_id.clone(),
            text: "second turn".into(),
            attachments: Vec::new(),
            steer: false,
            turn_id: None,
            client_message_id: None,
        })
        .await
        .expect("send message");
    match accepted {
        ResponseBody::MessageAccepted {
            thread_id: accepted_thread,
            turn_id: accepted_turn,
            seq,
            queued_message_id: _,
            unrecorded: _,
            steer_pending: _,
        } => {
            assert_eq!(accepted_thread, thread_id);
            assert_ne!(accepted_turn, first_turn_id, "the next turn gets a new id");
            assert!(seq > 0);
        }
        other => panic!("unexpected send response: {other:?}"),
    }

    daemon.stop().await;
}

#[tokio::test]
async fn a_thread_runs_in_its_new_worktree_and_the_tracker_shows_the_thread() {
    // The test keeps the data directory so it can stop the daemon, remove the
    // thread the way a deletion would, and boot again over the same store.
    let data_dir = tempfile::tempdir().expect("data");
    let daemon = boot_at(
        data_dir.path().to_path_buf(),
        None,
        ThreadManagerOptions::default(),
        FakeHarness::new(),
        true,
        None,
        None,
    )
    .await;
    let host = host_id_for(&daemon).await;
    let repo = git_repo();
    let location = tempfile::tempdir().expect("worktree location");
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    // The location and prefix are this machine's, read by the daemon that
    // would create the checkout.
    match client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(location.path().to_string_lossy().into_owned()),
                branch_prefix: "feat".into(),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect("save worktree settings")
    {
        ResponseBody::WorktreeSettings { settings } => {
            assert_eq!(settings.branch_prefix, "feat");
            assert_eq!(
                settings.location.as_deref(),
                Some(location.path().to_string_lossy().as_ref())
            );
        }
        other => panic!("unexpected settings response: {other:?}"),
    }
    match client
        .request(ClientRequest::GetWorktreeSettings)
        .await
        .expect("read worktree settings")
    {
        ResponseBody::WorktreeSettings { settings } => {
            assert_eq!(settings.branch_prefix, "feat");
        }
        other => panic!("unexpected settings response: {other:?}"),
    }

    let created = match client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: repo.path().to_string_lossy().into_owned(),
            model: "fake-model".into(),
            prompt: "Add the marker file [[write:marker.txt]]hello\n".into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::FullAccess,
            reasoning_effort: None,
            fast: false,
            worktree: Some(rein_protocol::WorktreeRequest::Generated(true)),
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create a thread in a worktree")
    {
        ResponseBody::ThreadCreated {
            thread_id, summary, ..
        } => (thread_id, summary),
        other => panic!("unexpected create response: {other:?}"),
    };
    let (thread_id, summary) = created;
    let workspace = Path::new(&summary.workspace_path).to_path_buf();
    assert!(
        workspace.starts_with(location.path()),
        "{} is not under {}",
        workspace.display(),
        location.path().display()
    );
    let branch = summary.branch.clone().expect("the worktree's branch");
    assert!(branch.starts_with("feat/"), "{branch}");
    assert_eq!(
        git_in(&workspace, &["rev-parse", "--abbrev-ref", "HEAD"]),
        branch
    );
    assert!(
        !repo.path().join("marker.txt").exists(),
        "the main checkout is never written to"
    );

    client.wait_for_turn_completed().await;
    // The fake harness writes into the workspace it was started with, so this
    // proves the first session ran in the worktree.
    let marker = workspace.join("marker.txt");
    assert!(marker.is_file(), "the session wrote {}", marker.display());
    assert!(!repo.path().join("marker.txt").exists());

    // The thread list names the checkout, and Settings lists it as the
    // thread's own worktree.
    let tracked = match client
        .request(ClientRequest::ListWorktrees)
        .await
        .expect("list worktrees")
    {
        ResponseBody::Worktrees { worktrees } => worktrees,
        other => panic!("unexpected worktrees response: {other:?}"),
    };
    let entry = tracked
        .iter()
        .find(|worktree| worktree.path == summary.workspace_path)
        .expect("the thread's worktree is tracked");
    assert_eq!(entry.branch.as_deref(), Some(branch.as_str()));
    assert_eq!(entry.origin, rein_protocol::WorktreeOrigin::Thread);
    assert!(
        entry
            .accessed_by
            .iter()
            .any(|access| access.thread_id == thread_id),
        "the thread owns its worktree: {entry:?}"
    );

    // An untracked marker is uncommitted work: a plain clear keeps it.
    let outcome = match client
        .request(ClientRequest::ClearWorktrees {
            paths: Some(vec![summary.workspace_path.clone()]),
            force: false,
            bulk: false,
            seen: Default::default(),
        })
        .await
        .expect("clear the worktree")
    {
        ResponseBody::WorktreesCleared {
            removed, skipped, ..
        } => (removed, skipped),
        other => panic!("unexpected clear response: {other:?}"),
    };
    assert!(outcome.0.is_empty());
    assert!(
        outcome
            .1
            .iter()
            .any(|skip| skip.path == summary.workspace_path
                && skip.reason.to_lowercase().contains("uncommitted")),
        "a dirty worktree is refused: {outcome:?}"
    );
    assert!(marker.is_file());

    std::fs::remove_file(&marker).expect("remove the marker");

    // Delete the thread, then boot again over the same worktree store. The row
    // must still be there — the create-time registration is what keeps it —
    // and it must still be clearable.
    daemon.stop().await;
    delete_thread_row(data_dir.path(), &thread_id).await;
    let daemon = boot_at(
        data_dir.path().to_path_buf(),
        None,
        ThreadManagerOptions::default(),
        FakeHarness::new(),
        true,
        None,
        None,
    )
    .await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    match client
        .request(ClientRequest::ListThreads {
            filter: ThreadFilter::default(),
        })
        .await
        .expect("list threads after the deletion")
    {
        ResponseBody::Threads { threads, .. } => assert!(
            threads.iter().all(|thread| thread.thread_id != thread_id),
            "the thread was deleted: {threads:?}"
        ),
        other => panic!("unexpected list response: {other:?}"),
    }
    let tracked = match client
        .request(ClientRequest::ListWorktrees)
        .await
        .expect("list worktrees after the deletion")
    {
        ResponseBody::Worktrees { worktrees } => worktrees,
        other => panic!("unexpected worktrees response: {other:?}"),
    };
    let entry = tracked
        .iter()
        .find(|worktree| worktree.path == summary.workspace_path)
        .unwrap_or_else(|| panic!("the deleted thread's worktree is still listed: {tracked:?}"));
    assert_eq!(entry.origin, rein_protocol::WorktreeOrigin::Thread);
    assert_eq!(entry.branch.as_deref(), Some(branch.as_str()));
    assert!(entry.exists);

    let outcome = match client
        .request(ClientRequest::ClearWorktrees {
            paths: Some(vec![summary.workspace_path.clone()]),
            force: false,
            bulk: false,
            seen: Default::default(),
        })
        .await
        .expect("clear the checkout left by the deleted thread")
    {
        ResponseBody::WorktreesCleared {
            removed, skipped, ..
        } => (removed, skipped),
        other => panic!("unexpected clear response: {other:?}"),
    };
    assert_eq!(outcome.0, vec![summary.workspace_path.clone()]);
    assert!(outcome.1.is_empty(), "{:?}", outcome.1);
    assert!(!workspace.exists());
    match client
        .request(ClientRequest::ListWorktrees)
        .await
        .expect("list after clearing")
    {
        ResponseBody::Worktrees { worktrees } => assert!(
            worktrees
                .iter()
                .all(|worktree| worktree.path != summary.workspace_path),
            "the cleared row is forgotten: {worktrees:?}"
        ),
        other => panic!("unexpected worktrees response: {other:?}"),
    }

    daemon.stop().await;
}

/// Removes a thread's durable row, which is what a deletion removes.
///
/// The daemon has no delete-thread request yet, so the integration test edits
/// the journal directly; every other way of making a thread disappear would
/// also leave its row, and with it the live-derived worktree row, in place.
async fn delete_thread_row(data_dir: &Path, thread_id: &ThreadId) {
    let options = sqlx::sqlite::SqliteConnectOptions::new().filename(data_dir.join("events.db"));
    let pool = sqlx::SqlitePool::connect_with(options)
        .await
        .expect("open the daemon's journal");
    let deleted = sqlx::query("DELETE FROM daemon_threads WHERE thread_id = ?")
        .bind(thread_id.as_str())
        .execute(&pool)
        .await
        .expect("delete the thread row")
        .rows_affected();
    assert_eq!(deleted, 1, "the thread row was there to delete");
    pool.close().await;
}

#[tokio::test]
async fn a_named_branch_checked_out_elsewhere_is_refused() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let repo = git_repo();
    let elsewhere = tempfile::tempdir().expect("elsewhere");
    let other = elsewhere.path().join("busy");
    git_in(repo.path(), &["branch", "busy"]);
    git_in(
        repo.path(),
        &["worktree", "add", other.to_str().unwrap(), "busy"],
    );
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let error = client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: repo.path().to_string_lossy().into_owned(),
            model: "fake-model".into(),
            prompt: "use a busy branch".into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::FullAccess,
            reasoning_effort: None,
            fast: false,
            worktree: Some(rein_protocol::WorktreeRequest::Named("busy".into())),
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect_err("a branch already checked out cannot be reused");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(error.message.contains("already checked out"), "{error:?}");

    // Nothing was created for the refused request.
    match client
        .request(ClientRequest::ListThreads {
            filter: ThreadFilter::default(),
        })
        .await
        .expect("list threads")
    {
        ResponseBody::Threads { threads, .. } => assert!(threads.is_empty()),
        other => panic!("unexpected list response: {other:?}"),
    }

    daemon.stop().await;
}

#[tokio::test]
async fn a_worktree_for_another_host_is_refused_before_anything_is_created() {
    let daemon = boot().await;
    let repo = git_repo();
    let location = tempfile::tempdir().expect("location");
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(location.path().to_string_lossy().into_owned()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect("save worktree settings");

    // This daemon only creates threads for its own host; the other host's
    // daemon is the one that would resolve the workspace and make the
    // checkout there.
    let error = client
        .request(ClientRequest::CreateThread {
            host: HostId::new("host_elsewhere"),
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: repo.path().to_string_lossy().into_owned(),
            model: "fake-model".into(),
            prompt: "elsewhere".into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::FullAccess,
            reasoning_effort: None,
            fast: false,
            worktree: Some(rein_protocol::WorktreeRequest::Generated(true)),
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect_err("another host's thread is not this daemon's");
    assert_eq!(error.code, ProtoErrorCode::Unsupported);
    assert_eq!(
        std::fs::read_dir(location.path()).expect("list").count(),
        0,
        "nothing was created on this machine"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn worktree_settings_refuse_a_relative_location() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let error = client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some("relative/path".into()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect_err("a relative location is not a path on the machine");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(error.message.contains("absolute path"), "{error:?}");
    assert!(
        error
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("absolute path")),
        "the hint fits a relative path: {error:?}"
    );

    // A branch prefix that cannot start a name gets a hint about the prefix,
    // not about paths.
    let error = client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                branch_prefix: ".hidden".into(),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect_err("a prefix that cannot start a branch name is refused");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(error.message.contains("branch prefix"), "{error:?}");
    assert!(
        error
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("prefix") || hint.contains("branch")),
        "the hint fits the prefix: {error:?}"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn worktree_settings_refuse_a_location_inside_a_registered_project() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let repo = git_repo();
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: repo.path().to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the project");

    let inside = repo.path().join("inside");
    std::fs::create_dir(&inside).expect("inside");
    let error = client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(inside.to_string_lossy().into_owned()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect_err("worktrees under the main checkout would dirty it");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(
        error.message.contains("inside the project checkout"),
        "{error:?}"
    );
    assert!(
        error
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("outside the project checkout")),
        "{error:?}"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn worktree_settings_refuse_a_location_that_holds_the_project_itself() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let root = tempfile::tempdir().expect("root");
    let repo = root.path().join("api");
    std::fs::create_dir(&repo).expect("api");
    git_in(&repo, &["init", "-b", "main"]);
    git_in(&repo, &["config", "user.name", "rein test"]);
    git_in(&repo, &["config", "user.email", "test@example.invalid"]);
    git_in(&repo, &["config", "commit.gpgsign", "false"]);
    std::fs::write(repo.join("a.txt"), "one\n").expect("write");
    git_in(&repo, &["add", "a.txt"]);
    git_in(&repo, &["commit", "-m", "Initial commit"]);

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: repo.to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the project");

    // New checkouts go to `<location>/api/<branch>`, which is the main
    // checkout itself when the location is its parent folder.
    let error = client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(root.path().to_string_lossy().into_owned()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect_err("the destination would sit in the main checkout");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(
        error.message.contains("inside the project checkout"),
        "{error:?}"
    );
    assert!(
        error
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("outside the project checkout")),
        "{error:?}"
    );

    daemon.stop().await;
}

/// A project registered at a linked worktree is named after the main checkout,
/// so a location holding that name can put new checkouts in the registered
/// checkout itself even though the path is nowhere near it. Creation refuses
/// that; saving the setting must refuse it too.
#[tokio::test]
async fn worktree_settings_refuse_a_location_that_holds_a_linked_worktrees_checkout() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let root = tempfile::tempdir().expect("root");
    let main = root.path().join("api");
    std::fs::create_dir(&main).expect("api");
    git_in(&main, &["init", "-b", "main"]);
    git_in(&main, &["config", "user.name", "rein test"]);
    git_in(&main, &["config", "user.email", "test@example.invalid"]);
    git_in(&main, &["config", "commit.gpgsign", "false"]);
    std::fs::write(main.join("a.txt"), "one\n").expect("write");
    git_in(&main, &["add", "a.txt"]);
    git_in(&main, &["commit", "-m", "Initial commit"]);

    // A linked worktree that happens to carry the main checkout's folder name:
    // the project is named after `api`, so a location of `<root>/wt` holds the
    // checkout destination `<root>/wt/api`, which is this workspace itself.
    let container = root.path().join("wt");
    std::fs::create_dir(&container).expect("wt");
    let linked = container.join("api");
    git_in(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: linked.to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the linked worktree as the project");

    let error = client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(container.to_string_lossy().into_owned()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect_err("the destination is the registered checkout itself");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(
        error.message.contains("inside the project checkout"),
        "{error:?}"
    );
    match client
        .request(ClientRequest::GetWorktreeSettings)
        .await
        .expect("read worktree settings")
    {
        ResponseBody::WorktreeSettings { settings } => {
            assert_eq!(
                settings.location, None,
                "the refused location was not saved"
            );
        }
        other => panic!("unexpected settings response: {other:?}"),
    }

    daemon.stop().await;
}

/// A project registered at a linked worktree is named after the main checkout,
/// so Location `<root>` holds the destination `<root>/api`, which is the main
/// checkout itself even though the registered workspace is elsewhere.
#[tokio::test]
async fn worktree_settings_refuse_a_location_that_holds_a_linked_worktrees_main_checkout() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let root = tempfile::tempdir().expect("root");
    let main = root.path().join("api");
    std::fs::create_dir(&main).expect("api");
    git_in(&main, &["init", "-b", "main"]);
    git_in(&main, &["config", "user.name", "rein test"]);
    git_in(&main, &["config", "user.email", "test@example.invalid"]);
    git_in(&main, &["config", "commit.gpgsign", "false"]);
    std::fs::write(main.join("a.txt"), "one\n").expect("write");
    git_in(&main, &["add", "a.txt"]);
    git_in(&main, &["commit", "-m", "Initial commit"]);

    let container = root.path().join("wt");
    std::fs::create_dir(&container).expect("wt");
    let linked = container.join("feature");
    git_in(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: linked.to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the linked worktree as the project");

    let error = client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(root.path().to_string_lossy().into_owned()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect_err("the destination is the main checkout, not the linked one");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(
        error.message.contains("inside the project checkout"),
        "{error:?}"
    );
    assert!(
        error.message.contains(&main.to_string_lossy().into_owned()),
        "the refusal names the main checkout: {error:?}"
    );
    match client
        .request(ClientRequest::GetWorktreeSettings)
        .await
        .expect("read worktree settings")
    {
        ResponseBody::WorktreeSettings { settings } => {
            assert_eq!(
                settings.location, None,
                "the refused location was not saved"
            );
        }
        other => panic!("unexpected settings response: {other:?}"),
    }

    daemon.stop().await;
}

/// An unreadable worktree registration means a location cannot be checked
/// against its project. The hint asks the person to repair the git metadata
/// instead of pointing at the location setting, which was not the problem.
#[tokio::test]
async fn worktree_settings_hint_asks_to_repair_an_unreadable_registration() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let repo = git_repo();
    let root = tempfile::tempdir().expect("root");
    let linked = root.path().join("linked");
    git_in(
        repo.path(),
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );
    let admin = std::fs::read_dir(repo.path().join(".git").join("worktrees"))
        .expect("admin entries")
        .flatten()
        .map(|entry| entry.path())
        .next()
        .expect("the linked worktree's admin dir");
    std::fs::remove_file(admin.join("gitdir")).expect("remove gitdir");
    std::fs::create_dir(admin.join("gitdir")).expect("unreadable gitdir");

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: repo.path().to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the project");

    let location = tempfile::tempdir().expect("location");
    let error = client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(location.path().to_string_lossy().into_owned()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect_err("the repository's registrations cannot be read");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(
        error.message.contains("could not be checked"),
        "the message names the unreadable check: {error:?}"
    );
    assert_eq!(
        error.hint.as_deref(),
        Some("Repair the repository's git worktree metadata and try again"),
        "the hint asks for the repository metadata to be repaired: {error:?}"
    );

    daemon.stop().await;
}

/// A project registered at a bare repository's worktree is named after the
/// repository's git directory, so Location `<root>` holds it. The refusal says
/// that the destination is the bare repository's git directory and what to do.
#[tokio::test]
async fn worktree_settings_refuse_a_location_that_holds_a_bare_repositorys_worktree() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let root = tempfile::tempdir().expect("root");
    let source = git_repo();
    git_in(
        root.path(),
        &[
            "clone",
            "-q",
            "--bare",
            source.path().to_str().unwrap(),
            "project.git",
        ],
    );
    let bare = root.path().join("project.git");
    let linked = root.path().join("linked");
    git_in(
        &bare,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: linked.to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the bare repository's worktree as the project");

    let error = client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(root.path().to_string_lossy().into_owned()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect_err("the destination is the bare repository's git directory");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(
        error
            .message
            .contains("inside the bare repository's git directory"),
        "{error:?}"
    );
    assert!(
        error.message.contains(&bare.to_string_lossy().into_owned()),
        "the refusal names the git directory: {error:?}"
    );
    assert!(
        error.message.contains("choose a folder outside it"),
        "the refusal says what to do: {error:?}"
    );
    assert!(
        error
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("outside the project checkout")),
        "{error:?}"
    );

    daemon.stop().await;
}

/// A Location inside a sibling linked worktree puts new checkouts in another
/// thread's working tree, so saving it is refused too.
#[tokio::test]
async fn worktree_settings_refuse_a_location_inside_a_sibling_worktree() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let root = tempfile::tempdir().expect("root");
    let main = root.path().join("api");
    std::fs::create_dir(&main).expect("api");
    git_in(&main, &["init", "-b", "main"]);
    git_in(&main, &["config", "user.name", "rein test"]);
    git_in(&main, &["config", "user.email", "test@example.invalid"]);
    git_in(&main, &["config", "commit.gpgsign", "false"]);
    std::fs::write(main.join("a.txt"), "one\n").expect("write");
    git_in(&main, &["add", "a.txt"]);
    git_in(&main, &["commit", "-m", "Initial commit"]);
    let sibling = root.path().join("feature");
    git_in(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            sibling.to_str().unwrap(),
        ],
    );

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: main.to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the project");

    let error = client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(sibling.to_string_lossy().into_owned()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect_err("the destination is inside another worktree");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(error.message.contains("another worktree"), "{error:?}");
    assert!(
        error
            .message
            .contains(&sibling.to_string_lossy().into_owned()),
        "{error:?}"
    );
    assert!(
        error
            .hint
            .as_deref()
            .is_some_and(|hint| hint.contains("outside the project checkout")),
        "{error:?}"
    );

    daemon.stop().await;
}

/// A `--separate-git-dir` repository's main working tree is named `api`, not
/// its metadata directory `admin-meta`; saving a location that holds it must
/// refuse and name the working tree.
#[tokio::test]
async fn worktree_settings_refuse_a_separate_git_dir_main_checkout() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let root = tempfile::tempdir().expect("root");
    let main = root.path().join("api");
    std::fs::create_dir(&main).expect("api");
    let gitdir = root.path().join("admin-meta");
    git_in(
        root.path(),
        &[
            "init",
            "-q",
            "-b",
            "main",
            "--separate-git-dir",
            gitdir.to_str().unwrap(),
            main.to_str().unwrap(),
        ],
    );
    git_in(&main, &["config", "user.name", "rein test"]);
    git_in(&main, &["config", "user.email", "test@example.invalid"]);
    git_in(&main, &["config", "commit.gpgsign", "false"]);
    std::fs::write(main.join("a.txt"), "one\n").expect("write");
    git_in(&main, &["add", "a.txt"]);
    git_in(&main, &["commit", "-m", "Initial commit"]);

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: main.to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the project");

    let error = client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(root.path().to_string_lossy().into_owned()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect_err("the destination is the real main checkout");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(
        error.message.contains("inside the project checkout"),
        "{error:?}"
    );
    assert!(
        error.message.contains(&main.to_string_lossy().into_owned()),
        "the refusal names the working tree: {error:?}"
    );
    assert!(
        !error.message.contains("admin-meta"),
        "the refusal does not name the metadata directory: {error:?}"
    );
    match client
        .request(ClientRequest::GetWorktreeSettings)
        .await
        .expect("read worktree settings")
    {
        ResponseBody::WorktreeSettings { settings } => {
            assert_eq!(
                settings.location, None,
                "the refused location was not saved"
            );
        }
        other => panic!("unexpected settings response: {other:?}"),
    }

    daemon.stop().await;
}

/// A `--separate-git-dir` repository whose metadata dir sits under an unrelated
/// parent leaves nothing that proves the main checkout when the project is a
/// linked worktree. Saving a location that could hold it is refused, and the
/// refusal never names the metadata directory.
///
/// The metadata dir is tried under its own name and under `.git`: git reports
/// the parent of a metadata dir called `.git` as the main worktree, and saving
/// a location inside the real checkout must still be refused.
#[tokio::test]
async fn worktree_settings_refuse_an_unprovable_main_checkout() {
    refuse_an_unprovable_main_checkout("admin-meta").await;
    refuse_an_unprovable_main_checkout(".git").await;
}

/// [`worktree_settings_refuse_an_unprovable_main_checkout`] for one metadata
/// directory name.
async fn refuse_an_unprovable_main_checkout(metadata: &str) {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let root = tempfile::tempdir().expect("root");
    std::fs::create_dir(root.path().join("meta")).expect("meta");
    let main = root.path().join("code").join("api");
    std::fs::create_dir_all(&main).expect("api");
    let gitdir = root.path().join("meta").join(metadata);
    git_in(
        root.path(),
        &[
            "init",
            "-q",
            "-b",
            "main",
            "--separate-git-dir",
            gitdir.to_str().unwrap(),
            main.to_str().unwrap(),
        ],
    );
    git_in(&main, &["config", "user.name", "rein test"]);
    git_in(&main, &["config", "user.email", "test@example.invalid"]);
    git_in(&main, &["config", "commit.gpgsign", "false"]);
    std::fs::write(main.join("a.txt"), "one\n").expect("write");
    git_in(&main, &["add", "a.txt"]);
    git_in(&main, &["commit", "-m", "Initial commit"]);
    let linked = root.path().join("code").join("linked");
    git_in(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "feature",
            linked.to_str().unwrap(),
        ],
    );

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: linked.to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the linked worktree as the project");

    for location in [main.clone(), main.join("nested")] {
        let error = client
            .request(ClientRequest::SetWorktreeSettings {
                settings: rein_protocol::WorktreeSettings {
                    location: Some(location.to_string_lossy().into_owned()),
                    ..rein_protocol::WorktreeSettings::default()
                },
            })
            .await
            .expect_err("the main checkout cannot be proved");
        assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
        assert!(
            error.message.contains("main checkout could not be found"),
            "{error:?}"
        );
        assert!(
            !error.message.contains(metadata) && !error.message.contains("api.git"),
            "the refusal never names the metadata directory: {error:?}"
        );
    }
    match client
        .request(ClientRequest::GetWorktreeSettings)
        .await
        .expect("read worktree settings")
    {
        ResponseBody::WorktreeSettings { settings } => {
            assert_eq!(
                settings.location, None,
                "the refused location was not saved"
            );
        }
        other => panic!("unexpected settings response: {other:?}"),
    }

    daemon.stop().await;
}

/// A metadata parent with a linked worktree below it proves nothing from a
/// tracked name that resolves inside that worktree. With the metadata dir at
/// `meta/.git`, the real checkout at `code/api` and the project registered as
/// the linked worktree `meta/docs`, the tracked `docs/README.md` is the
/// worktree's own file. Saving a location in an ignored repository inside the
/// real main checkout is refused instead of accepted because `meta` looks like
/// the main worktree.
#[tokio::test]
async fn worktree_settings_refuse_a_metadata_parent_proved_by_its_workspace() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let root = tempfile::tempdir().expect("root");
    std::fs::create_dir(root.path().join("meta")).expect("meta");
    let main = root.path().join("code").join("api");
    std::fs::create_dir_all(&main).expect("api");
    git_in(
        root.path(),
        &[
            "init",
            "-q",
            "-b",
            "main",
            "--separate-git-dir",
            root.path().join("meta").join(".git").to_str().unwrap(),
            main.to_str().unwrap(),
        ],
    );
    git_in(&main, &["config", "user.name", "rein test"]);
    git_in(&main, &["config", "user.email", "test@example.invalid"]);
    git_in(&main, &["config", "commit.gpgsign", "false"]);
    std::fs::write(main.join(".gitignore"), "vendor/\n").expect("ignore");
    std::fs::write(main.join("README.md"), "hello\n").expect("readme");
    std::fs::create_dir(main.join("docs")).expect("docs");
    std::fs::write(main.join("docs").join("README.md"), "docs\n").expect("docs readme");
    git_in(&main, &["add", ".gitignore", "README.md", "docs/README.md"]);
    git_in(&main, &["commit", "-m", "Initial commit"]);
    let workspace = root.path().join("meta").join("docs");
    git_in(
        &main,
        &[
            "worktree",
            "add",
            "-q",
            "-b",
            "docs",
            workspace.to_str().unwrap(),
        ],
    );
    // An ignored repository inside the real main checkout keeps the location's
    // deepest existing ancestor out of this repository, so only the main
    // checkout proof can refuse it.
    let nested = main.join("vendor").join("lib");
    std::fs::create_dir_all(&nested).expect("nested repository");
    git_in(&nested, &["init", "-q", "-b", "main"]);

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: workspace.to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the linked worktree as the project");

    let error = client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(nested.to_string_lossy().into_owned()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect_err("the metadata parent cannot prove the main checkout");
    assert_eq!(error.code, ProtoErrorCode::InvalidRequest);
    assert!(
        error.message.contains("main checkout could not be found"),
        "{error:?}"
    );
    match client
        .request(ClientRequest::GetWorktreeSettings)
        .await
        .expect("read worktree settings")
    {
        ResponseBody::WorktreeSettings { settings } => {
            assert_eq!(
                settings.location, None,
                "the refused location was not saved"
            );
        }
        other => panic!("unexpected settings response: {other:?}"),
    }

    daemon.stop().await;
}

/// A registered project whose folder was deleted (or whose git repository is
/// gone) must not block every save: the location is checked against the
/// projects that are still there, and the save succeeds.
#[tokio::test]
async fn worktree_settings_save_succeeds_when_a_registered_project_is_gone() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let root = tempfile::tempdir().expect("root");
    let project = root.path().join("api");
    std::fs::create_dir(&project).expect("api");
    git_in(&project, &["init", "-q", "-b", "main"]);
    git_in(&project, &["config", "user.name", "rein test"]);
    git_in(&project, &["config", "user.email", "test@example.invalid"]);
    git_in(&project, &["config", "commit.gpgsign", "false"]);
    std::fs::write(project.join("a.txt"), "one\n").expect("write");
    git_in(&project, &["add", "a.txt"]);
    git_in(&project, &["commit", "-m", "Initial commit"]);

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: project.to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the project");
    std::fs::remove_dir_all(&project).expect("delete the project folder");

    let location = root.path().join("checkouts");
    let location_text = location.to_string_lossy().into_owned();
    match client
        .request(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(location_text.clone()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await
        .expect("a project whose folder is gone does not block the save")
    {
        ResponseBody::WorktreeSettings { settings } => {
            assert_eq!(settings.location, Some(location_text));
        }
        other => panic!("unexpected settings response: {other:?}"),
    }

    daemon.stop().await;
}

/// A create that was interrupted before its thread existed is finished before
/// the next daemon starts serving.
#[tokio::test]
async fn a_pending_worktree_create_is_gone_before_the_daemon_serves() {
    let data_dir = tempfile::tempdir().expect("data");
    let repo = git_repo();
    let created = rein_daemon::worktrees::create::create_blocking(
        repo.path(),
        &rein_protocol::WorktreeRequest::Named("boot/pending".into()),
        "pending",
        &rein_protocol::WorktreeSettings::default(),
        data_dir.path(),
        None,
    )
    .expect("create");
    assert!(created.path.is_dir(), "the checkout exists before boot");

    let daemon = boot_at(
        data_dir.path().to_path_buf(),
        None,
        ThreadManagerOptions::default(),
        FakeHarness::new(),
        true,
        None,
        None,
    )
    .await;
    assert!(!created.path.exists(), "startup finished the rollback");
    let listed = git_in(repo.path(), &["worktree", "list", "--porcelain"]);
    assert_eq!(
        listed
            .lines()
            .filter(|line| line.starts_with("worktree "))
            .count(),
        1,
        "only the main checkout remains before the daemon serves"
    );
    daemon.stop().await;
}

/// The data-directory lock is taken before journal restore and recovery, so a
/// second daemon refuses and touches nothing the first one owns.
#[tokio::test]
async fn a_second_daemon_on_the_same_data_directory_touches_nothing() {
    let data_dir = tempfile::tempdir().expect("data");
    let first = boot_at(
        data_dir.path().to_path_buf(),
        None,
        ThreadManagerOptions::default(),
        FakeHarness::new(),
        true,
        None,
        None,
    )
    .await;
    let repo = git_repo();
    let created = rein_daemon::worktrees::create::create_blocking(
        repo.path(),
        &rein_protocol::WorktreeRequest::Named("second/daemon".into()),
        "pending",
        &rein_protocol::WorktreeSettings::default(),
        data_dir.path(),
        None,
    )
    .expect("create");
    let pending = std::fs::read_dir(data_dir.path().join("worktrees-pending"))
        .expect("pending records")
        .count();
    assert_eq!(pending, 1, "one create is waiting for a thread");

    let config = Config {
        data_dir: data_dir.path().to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    };
    let error = match DaemonBuilder::new(config)
        .without_title_agents()
        .build()
        .await
    {
        Ok(_) => panic!("a second daemon on one data directory is refused"),
        Err(error) => error,
    };
    assert!(error.to_string().contains("another rein daemon"), "{error}");
    assert!(created.path.is_dir(), "the pending checkout is untouched");
    assert_eq!(
        std::fs::read_dir(data_dir.path().join("worktrees-pending"))
            .expect("pending records")
            .count(),
        1,
        "the recovery record is untouched"
    );

    first.stop().await;
    assert!(
        created.path.is_dir(),
        "the first daemon's shutdown did not roll back a create it never tracked"
    );
    assert_eq!(
        std::fs::read_dir(data_dir.path().join("worktrees-pending"))
            .expect("pending records")
            .count(),
        1,
        "the recovery record survived the first daemon's shutdown"
    );
    let swept = rein_daemon::worktrees::create::sweep_pending(data_dir.path(), &[]);
    assert_eq!(swept, vec![created.path.clone()]);
}

#[tokio::test]
async fn a_bad_saved_worktree_setting_does_not_stop_the_daemon() {
    let data_dir = tempfile::tempdir().expect("data");
    std::fs::write(
        data_dir.path().join("worktree-settings.json"),
        r#"{"branch_prefix":".hidden"}"#,
    )
    .expect("write the bad setting");
    // The daemon must still start, with the defaults in place.
    let daemon = boot_at(
        data_dir.path().to_path_buf(),
        Some(data_dir),
        ThreadManagerOptions::default(),
        FakeHarness::new(),
        true,
        None,
        None,
    )
    .await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    match client
        .request(ClientRequest::GetWorktreeSettings)
        .await
        .expect("read worktree settings")
    {
        ResponseBody::WorktreeSettings { settings } => {
            assert_eq!(settings.branch_prefix, "rein/");
        }
        other => panic!("unexpected settings response: {other:?}"),
    }
    daemon.stop().await;
}

#[tokio::test]
async fn skills_list_returns_the_install_matrix_and_conflicts() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    match client
        .request(ClientRequest::SkillsList { host: host.clone() })
        .await
        .expect("list skills")
    {
        ResponseBody::Skills { inventory } => {
            assert!(inventory.skills.is_empty());
            assert_eq!(inventory.harnesses.len(), 4);
            let harnesses: Vec<_> = inventory
                .harnesses
                .iter()
                .map(|entry| entry.harness)
                .collect();
            for harness in [
                HarnessKind::ClaudeCode,
                HarnessKind::Codex,
                HarnessKind::Opencode,
                HarnessKind::Antigravity,
            ] {
                assert!(harnesses.contains(&harness), "missing {harness:?}");
            }
        }
        other => panic!("unexpected skills response: {other:?}"),
    }

    match client
        .request(ClientRequest::SkillsConflicts { host })
        .await
        .expect("list conflicts")
    {
        ResponseBody::SkillConflicts { conflicts } => assert!(conflicts.is_empty()),
        other => panic!("unexpected conflicts response: {other:?}"),
    }

    daemon.stop().await;
}

#[tokio::test]
async fn harness_models_are_served_from_cache_and_pushed_when_detected() {
    let daemon = boot_isolated().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let listed = client
        .request(ClientRequest::ListHarnessModels {
            host: None,
            refresh: false,
            harness: None,
            agent_id: None,
        })
        .await
        .expect("list models");
    let ResponseBody::HarnessModels { catalogs, models } = listed else {
        panic!("unexpected response: {listed:?}");
    };
    assert!(models.is_empty(), "no single harness was asked for");
    assert_eq!(catalogs.len(), 1);
    assert_eq!(catalogs[0].harness, HarnessKind::ClaudeCode);

    // The detected list arrives as an event even if the reply was early.
    let ready = tokio::time::timeout(EVENT_TIMEOUT, async {
        if catalogs[0].status == rein_protocol::HarnessModelStatus::Ready {
            return catalogs[0].clone();
        }
        loop {
            if let ServerFrame::HarnessModelsEvent { catalog } = client.read_frame().await
                && catalog.status == rein_protocol::HarnessModelStatus::Ready
            {
                return catalog;
            }
        }
    })
    .await
    .expect("models detected");
    let ids: Vec<&str> = ready.models.iter().map(|model| model.id.as_str()).collect();
    // No `default` placeholder row: the harness's own default model is marked.
    assert_eq!(ids, ["fake-model"]);
    assert!(ready.models[0].is_default);
    assert_eq!(ready.source, rein_protocol::HarnessModelSource::Harness);

    // A cached read afterwards answers Ready straight away.
    let again = client
        .request(ClientRequest::ListHarnessModels {
            host: None,
            refresh: false,
            harness: Some(HarnessKind::ClaudeCode),
            agent_id: None,
        })
        .await
        .expect("list again");
    let ResponseBody::HarnessModels { catalogs, .. } = again else {
        panic!("unexpected response: {again:?}");
    };
    assert_eq!(catalogs[0].status, rein_protocol::HarnessModelStatus::Ready);
    assert_eq!(catalogs[0].models.len(), 1);
    daemon.stop().await;
}

#[tokio::test]
async fn a_1_2_client_reads_one_harness_on_this_host_as_a_flat_list() {
    let daemon = boot_isolated().await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::ListHarnessModels {
            host: None,
            refresh: false,
            harness: None,
            agent_id: None,
        })
        .await
        .expect("start detection");
    // Wait for detection so the flat list has something to carry.
    tokio::time::timeout(EVENT_TIMEOUT, async {
        loop {
            if let ServerFrame::HarnessModelsEvent { catalog } = client.read_frame().await
                && catalog.status == rein_protocol::HarnessModelStatus::Ready
            {
                return;
            }
        }
    })
    .await
    .expect("models detected");

    let response = client
        .request(ClientRequest::ListHarnessModels {
            host: Some(host.clone()),
            refresh: false,
            harness: Some(HarnessKind::ClaudeCode),
            agent_id: None,
        })
        .await
        .expect("list one harness");
    let ResponseBody::HarnessModels { catalogs, models } = response else {
        panic!("unexpected response: {response:?}");
    };
    assert_eq!(catalogs.len(), 1);
    assert_eq!(models, ["fake-model"]);

    // A harness this build does not run has no list (it is not an error).
    let response = client
        .request(ClientRequest::ListHarnessModels {
            host: Some(host),
            refresh: false,
            harness: Some(HarnessKind::Codex),
            agent_id: None,
        })
        .await
        .expect("an unregistered harness lists nothing");
    assert!(matches!(
        response,
        ResponseBody::HarnessModels { catalogs, models } if catalogs.is_empty() && models.is_empty()
    ));

    // Another host's lists live on its own daemon.
    let error = client
        .request(ClientRequest::ListHarnessModels {
            host: Some(HostId::new("other-host")),
            refresh: false,
            harness: Some(HarnessKind::ClaudeCode),
            agent_id: None,
        })
        .await
        .expect_err("another host is not served here");
    assert_eq!(error.code, rein_protocol::ProtoErrorCode::NotFound);
    daemon.stop().await;
}

#[tokio::test]
async fn a_thread_without_a_chosen_model_is_refused() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let create = |model: &str| ClientRequest::CreateThread {
        host: host.clone(),
        harness: HarnessKind::ClaudeCode,
        agent_id: None,
        workspace_path: "/tmp/rein-workspace".into(),
        model: model.into(),
        prompt: "no model".into(),
        attachments: Vec::new(),
        runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
        reasoning_effort: None,
        fast: false,
        worktree: None,
        start_from_origin: false,
        chat: false,
        start_id: None,
        group: None,
    };
    for model in ["", "   ", "\t\n"] {
        let error = client
            .request(create(model))
            .await
            .expect_err("a thread needs a chosen model");
        assert_eq!(
            error.code,
            rein_protocol::ProtoErrorCode::InvalidRequest,
            "{model:?}"
        );
        assert_eq!(error.message, "Choose a model", "{model:?}");
    }

    // Every harness lists its own `default` alias as a real choice (it
    // passes no model), so it is accepted; ids are stored trimmed.
    for (sent, stored) in [("  default ", "default"), (" fake-model\n", "fake-model")] {
        let created = client
            .request(create(sent))
            .await
            .expect("a chosen model starts the thread");
        let ResponseBody::ThreadCreated { summary, .. } = created else {
            panic!("unexpected response: {created:?}");
        };
        assert_eq!(summary.model, stored);
    }
    daemon.stop().await;
}

#[tokio::test]
async fn harness_versions_list_every_harness_and_treat_offline_as_unknown() {
    let daemon = boot_isolated().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    match client
        .request(ClientRequest::ListHarnessVersions)
        .await
        .expect("list harness versions")
    {
        ResponseBody::HarnessVersions {
            harnesses,
            installs_running,
        } => {
            assert_eq!(installs_running, Some(0), "nothing installs");
            assert_eq!(harnesses.len(), 4);
            // The offline registry is "unknown" for every row, not an error.
            assert!(harnesses.iter().all(|row| row.latest.is_none()));
            assert!(harnesses.iter().all(|row| !row.update_available));
            let claude = harnesses
                .iter()
                .find(|row| row.harness == HarnessKind::ClaudeCode)
                .expect("claude row");
            assert!(claude.installed.is_some(), "the fake harness is installed");
        }
        other => panic!("unexpected harness versions response: {other:?}"),
    }

    // GPT r3 verification: the count is the machine's real one.
    let installs = daemon.installs.clone().expect("kept");
    let ticket = installs.admit().expect("open");
    let running = |response| match response {
        ResponseBody::HarnessVersions {
            installs_running, ..
        } => installs_running,
        other => panic!("unexpected harness versions response: {other:?}"),
    };
    assert_eq!(
        running(
            client
                .request(ClientRequest::ListHarnessVersions)
                .await
                .expect("list")
        ),
        Some(1)
    );

    // ADR-161: the desktop app's restart holds installs. Refused while one
    // runs; once none does it closes admission until it is released.
    let hold = |id: &str| ClientRequest::HoldInstallsForRestart { hold_id: id.into() };
    assert_eq!(
        client.request(hold("h1")).await.expect("hold"),
        ResponseBody::InstallHold {
            held: false,
            installs_running: 1
        }
    );
    drop(ticket);
    assert_eq!(
        client.request(hold("h1")).await.expect("hold"),
        ResponseBody::InstallHold {
            held: true,
            installs_running: 0
        }
    );
    assert!(installs.admit().is_err(), "closed for the restart");
    client
        .request(ClientRequest::ReleaseInstallHold {
            hold_id: "h1".into(),
        })
        .await
        .expect("release");
    assert!(installs.admit().is_ok(), "open again");

    // Codex is not registered in this daemon, so there is nothing to update.
    let error = client
        .request(ClientRequest::UpdateHarness {
            harness: HarnessKind::Codex,
        })
        .await
        .expect_err("an uninstalled harness cannot be updated");
    assert_eq!(error.code, rein_protocol::ProtoErrorCode::NotFound);

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// Phase 5: metering, limits and auto-resume (ADR-024).
// ---------------------------------------------------------------------------

fn limit_script(
    reset_at: Option<chrono::DateTime<chrono::Utc>>,
) -> Vec<rein_harness::HarnessEvent> {
    use rein_harness::HarnessEvent;
    use rein_protocol::Usage;

    vec![
        HarnessEvent::Usage {
            usage: Usage {
                input_tokens: 10,
                output_tokens: 5,
                ..Usage::default()
            },
        },
        HarnessEvent::LimitHit {
            reset_at,
            auto_resume: true,
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Failed,
            usage: Usage::default(),
        },
    ]
}

fn resume_script() -> Vec<rein_harness::HarnessEvent> {
    use rein_harness::HarnessEvent;
    use rein_protocol::Usage;

    vec![
        HarnessEvent::TextDelta {
            text: "resumed".into(),
        },
        HarnessEvent::TurnCompleted {
            status: TurnStatus::Completed,
            usage: Usage {
                input_tokens: 1,
                output_tokens: 2,
                ..Usage::default()
            },
        },
    ]
}

fn resume_settings() -> LifecycleSettings {
    LifecycleSettings::default()
        .with_working_exit_grace(chrono::TimeDelta::milliseconds(80))
        .with_stale_bypass(chrono::TimeDelta::seconds(60))
}

fn resume_options() -> ThreadManagerOptions {
    ThreadManagerOptions {
        settings: resume_settings(),
        tick_interval: Duration::from_millis(20),
        clock: None,
    }
}

async fn stable_policy(client: &mut Client, failover: bool) {
    client
        .request(ClientRequest::SetAutoResumePolicy {
            policy: AutoResumePolicy {
                failover,
                jitter_ms: 0,
                ..AutoResumePolicy::default()
            },
        })
        .await
        .expect("set auto-resume policy");
}

async fn thread_summary(client: &mut Client, thread_id: &ThreadId) -> rein_protocol::ThreadSummary {
    match client
        .request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: 0,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .expect("get thread")
    {
        ResponseBody::Thread { summary, .. } => summary,
        other => panic!("unexpected GetThread response: {other:?}"),
    }
}

async fn thread_usage(client: &mut Client, thread_id: &ThreadId) -> rein_protocol::UsageReport {
    match client
        .request(ClientRequest::GetUsage {
            scope: UsageScope::Thread,
            scope_id: Some(thread_id.as_str().to_owned()),
            include_children: false,
            range: UsageRange::default(),
            group_by: UsageGroupBy::None,
            bucket: None,
            series_group_by: None,
            merge_models: false,
        })
        .await
        .expect("get usage")
    {
        ResponseBody::UsageReport { report } => report,
        other => panic!("unexpected GetUsage response: {other:?}"),
    }
}

async fn schedules(client: &mut Client) -> Vec<rein_protocol::ResumeSchedule> {
    match client
        .request(ClientRequest::ListResets)
        .await
        .expect("list resets")
    {
        ResponseBody::Resets { resets } => resets.schedules,
        other => panic!("unexpected ListResets response: {other:?}"),
    }
}

#[tokio::test]
async fn a_limit_hit_waits_in_active_and_auto_resumes_at_the_provider_reset() {
    let clock = ManualClock::new();
    let reset_at = clock.now() + chrono::TimeDelta::seconds(4);
    let daemon = boot_with(
        clocked_options(&clock, resume_settings()),
        FakeHarness::with_session_scripts(vec![limit_script(Some(reset_at)), resume_script()]),
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    stable_policy(&mut client, false).await;
    let summary = create_with_model(
        &mut client,
        host,
        "do the thing",
        HarnessKind::ClaudeCode,
        "claude-sonnet-5",
    )
    .await;
    let thread_id = summary.thread_id;

    let (_, event) = client
        .wait_event(|event| matches!(event, Event::UsageLimitHit { .. }))
        .await;
    match event {
        Event::UsageLimitHit {
            thread_id: limited,
            reset_at: Some(at),
            auto_resume,
        } => {
            assert_eq!(limited, thread_id);
            assert_eq!(at, reset_at);
            assert!(auto_resume);
        }
        other => panic!("unexpected limit event: {other:?}"),
    }

    let (_, status) = client.wait_for_turn_completed().await;
    assert_eq!(status, TurnStatus::Failed);
    let limited = thread_summary(&mut client, &thread_id).await;
    // A limit pause is not Working, even with auto-resume armed (ADR-056):
    // the thread waits in Active with its scheduled state.
    assert_eq!(limited.tab, ThreadTab::Done);
    assert!(!limited.lifecycle.working);
    assert_eq!(limited.lifecycle.section, Some(ThreadSection::Active));
    assert_eq!(limited.agent_state, AgentState::Scheduled);
    let resume_at = limited
        .resume_at
        .expect("a scheduled thread names its resume time");
    assert!(
        resume_at >= reset_at,
        "the resume target is never earlier than the provider reset"
    );
    let limit = limited.limit.clone().expect("the limit is summarised");
    assert_eq!(limit.harness, Some(HarnessKind::ClaudeCode));
    assert_eq!(limit.reset_at, Some(reset_at));

    match client
        .request(ClientRequest::GetLimits)
        .await
        .expect("limits")
    {
        ResponseBody::Limits { report } => assert!(!report.limits.is_empty()),
        other => panic!("unexpected GetLimits response: {other:?}"),
    }
    let persisted = schedules(&mut client).await;
    assert_eq!(persisted.len(), 1);
    assert_eq!(persisted[0].thread_id, thread_id);
    assert_eq!(persisted[0].state, ResumeState::Scheduled);

    // The provider resets: the schedule fires on the next tick and starts a
    // new turn. Time is the test's to move, so the schedule cannot come due
    // while the limit is being asserted.
    clock.advance(chrono::TimeDelta::seconds(5));
    client
        .wait_event(|event| {
            matches!(
                event,
                Event::ItemCompleted {
                    item: Item::Message { role: MessageRole::User, text, .. },
                    ..
                } if text.contains("usage limit reset")
            )
        })
        .await;
    client
        .wait_event(|event| matches!(event, Event::TurnStarted { .. }))
        .await;
    let (_, status) = client.wait_for_turn_completed().await;
    assert_eq!(status, TurnStatus::Completed);

    let usage = thread_usage(&mut client, &thread_id).await;
    assert_eq!(usage.totals.turns, 2);
    assert_eq!(usage.totals.input_tokens, 11);
    assert_eq!(usage.totals.output_tokens, 7);
    assert!(usage.totals.cost_micros > 0);

    let resets = schedules(&mut client).await;
    assert_eq!(resets[0].state, ResumeState::Fired);
    assert!(resets[0].last_error.is_none());

    // Cross the post-turn grace so the resumed turn is projected as done.
    clock.advance(chrono::TimeDelta::milliseconds(200));
    let (_, done) = client.wait_for_tab(ThreadTab::Done).await;
    assert_eq!(done.agent_state, AgentState::Done);
    assert!(
        done.resume_at.is_none(),
        "a fired schedule no longer names a resume time"
    );
    assert!(
        done.limit.is_none(),
        "a completed resume clears the limit summary"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn cancelling_auto_resume_returns_the_thread_to_rate_limited() {
    let reset_at = chrono::Utc::now() + chrono::Duration::hours(1);
    let daemon = boot_with(
        resume_options(),
        FakeHarness::with_session_scripts(vec![limit_script(Some(reset_at)), resume_script()]),
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    stable_policy(&mut client, false).await;
    let summary = create_with_model(
        &mut client,
        host,
        "do the thing",
        HarnessKind::ClaudeCode,
        "claude-sonnet-5",
    )
    .await;
    let thread_id = summary.thread_id;

    client
        .wait_event(|event| matches!(event, Event::UsageLimitHit { .. }))
        .await;
    client.wait_for_turn_completed().await;

    match client
        .request(ClientRequest::CancelResume {
            thread_id: thread_id.clone(),
        })
        .await
        .expect("cancel resume")
    {
        ResponseBody::ResumeChanged {
            schedule: Some(schedule),
        } => assert_eq!(schedule.state, ResumeState::Cancelled),
        other => panic!("unexpected CancelResume response: {other:?}"),
    }

    let cancelled = thread_summary(&mut client, &thread_id).await;
    assert_eq!(cancelled.tab, ThreadTab::Done);
    assert_eq!(cancelled.agent_state, AgentState::RateLimited);
    assert!(
        cancelled.resume_at.is_none(),
        "a cancelled schedule clears the resume target"
    );
    assert!(
        cancelled.limit.is_some(),
        "the observed limit stays visible after cancelling"
    );

    let quiet = tokio::time::timeout(
        Duration::from_millis(400),
        client.wait_event(|event| matches!(event, Event::TurnStarted { .. })),
    )
    .await;
    assert!(quiet.is_err(), "a cancelled schedule must not resume");

    assert_eq!(
        schedules(&mut client).await[0].state,
        ResumeState::Cancelled
    );

    let error = client
        .request(ClientRequest::ResumeNow {
            thread_id: thread_id.clone(),
        })
        .await
        .expect_err("a cancelled schedule cannot resume");
    assert_eq!(error.code, ProtoErrorCode::Conflict);

    daemon.stop().await;
}

#[tokio::test]
async fn resume_now_fires_a_scheduled_thread_without_waiting_for_the_reset() {
    let reset_at = chrono::Utc::now() + chrono::Duration::hours(1);
    let daemon = boot_with(
        resume_options(),
        FakeHarness::with_session_scripts(vec![limit_script(Some(reset_at)), resume_script()]),
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    stable_policy(&mut client, false).await;
    let summary = create_with_model(
        &mut client,
        host,
        "do the thing",
        HarnessKind::ClaudeCode,
        "claude-sonnet-5",
    )
    .await;
    let thread_id = summary.thread_id;

    client
        .wait_event(|event| matches!(event, Event::UsageLimitHit { .. }))
        .await;
    client.wait_for_turn_completed().await;

    match client
        .request(ClientRequest::ResumeNow {
            thread_id: thread_id.clone(),
        })
        .await
        .expect("resume now")
    {
        ResponseBody::ResumeChanged {
            schedule: Some(schedule),
        } => assert_eq!(schedule.state, ResumeState::Fired),
        other => panic!("unexpected ResumeNow response: {other:?}"),
    }

    client
        .wait_event(|event| matches!(event, Event::TurnStarted { .. }))
        .await;
    let (_, status) = client.wait_for_turn_completed().await;
    assert_eq!(status, TurnStatus::Completed);
    assert_eq!(thread_usage(&mut client, &thread_id).await.totals.turns, 2);
    assert_eq!(schedules(&mut client).await[0].state, ResumeState::Fired);
    let resumed = thread_summary(&mut client, &thread_id).await;
    assert!(resumed.resume_at.is_none());
    assert!(resumed.limit.is_none());

    daemon.stop().await;
}

#[tokio::test]
async fn resume_now_acknowledges_before_a_slow_first_send() {
    let reset_at = chrono::Utc::now() + chrono::Duration::hours(1);
    // The adapter holds the resumed turn's input until the test opens this
    // gate, so an answer that arrives first provably did not wait for the send.
    let (harness, gate) =
        FakeHarness::with_session_scripts(vec![limit_script(Some(reset_at)), resume_script()])
            .with_send_gate();
    let daemon = boot_with(resume_options(), harness).await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    stable_policy(&mut client, false).await;
    let summary = create_with_model(
        &mut client,
        host,
        "do the thing",
        HarnessKind::ClaudeCode,
        "claude-sonnet-5",
    )
    .await;
    let thread_id = summary.thread_id;
    client
        .wait_event(|event| matches!(event, Event::UsageLimitHit { .. }))
        .await;
    client.wait_for_turn_completed().await;

    match client
        .request(ClientRequest::ResumeNow {
            thread_id: thread_id.clone(),
        })
        .await
        .expect("resume now")
    {
        ResponseBody::ResumeChanged {
            schedule: Some(schedule),
        } => assert_eq!(schedule.state, ResumeState::Fired),
        other => panic!("unexpected ResumeNow response: {other:?}"),
    }
    assert!(
        !gate.is_released(),
        "ResumeNow answered while the harness was still holding the input"
    );

    // The resumed turn still runs and reports progress through events once the
    // adapter accepts the input.
    gate.release();
    client
        .wait_event(|event| matches!(event, Event::TurnStarted { .. }))
        .await;
    let (_, status) = client.wait_for_turn_completed().await;
    assert_eq!(status, TurnStatus::Completed);
    assert_eq!(thread_usage(&mut client, &thread_id).await.totals.turns, 2);

    daemon.stop().await;
}

#[tokio::test]
async fn send_message_acknowledges_before_a_slow_harness_write() {
    let (harness, gate) = FakeHarness::new().with_send_gate();
    let daemon = boot_with(resume_options(), harness).await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let summary = create_with_host(&mut client, host, "first", HarnessKind::ClaudeCode).await;
    let thread_id = summary.thread_id;
    client.wait_for_turn_completed().await;

    // The adapter now holds the text. The request must be acknowledged as soon
    // as the turn is recorded, not when the write lands.
    let accepted = client
        .request(ClientRequest::SendMessage {
            thread_id: thread_id.clone(),
            text: "second".into(),
            attachments: Vec::new(),
            steer: false,
            turn_id: None,
            client_message_id: None,
        })
        .await
        .expect("send");
    assert!(matches!(accepted, ResponseBody::MessageAccepted { .. }));
    assert!(
        !gate.is_released(),
        "SendMessage answered while the harness was still holding the write"
    );

    // The thread record stays available while that write is in flight, so a
    // snapshot or settings request queued behind it still answers.
    client
        .request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: 0,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .expect("get thread");
    assert!(!gate.is_released());

    gate.release();
    let (_, status) = client.wait_for_turn_completed().await;
    assert_eq!(status, TurnStatus::Completed);

    daemon.stop().await;
}

#[tokio::test]
async fn a_restart_rehydrates_the_summary_resume_target() {
    let reset_at = chrono::Utc::now() + chrono::Duration::hours(1);
    let mut daemon = boot_with(
        resume_options(),
        FakeHarness::with_session_scripts(vec![limit_script(Some(reset_at)), resume_script()]),
    )
    .await;
    let dir = daemon._dir.take().expect("temp dir").keep();
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let summary = create_with_model(
        &mut client,
        host,
        "do the thing",
        HarnessKind::ClaudeCode,
        "claude-sonnet-5",
    )
    .await;
    let thread_id = summary.thread_id;
    client
        .wait_event(|event| matches!(event, Event::UsageLimitHit { .. }))
        .await;
    client.wait_for_turn_completed().await;
    daemon.stop().await;

    let config = Config {
        data_dir: dir.clone(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    };
    let rebooted = DaemonBuilder::new(config)
        // Titles never spawn the machine's own Claude Code.
        .without_title_agents()
        .with_harness(Arc::new(FakeHarness::new()))
        .with_lifecycle(resume_options())
        .build()
        .await
        .expect("second daemon");
    let token = TokenStore::new(&dir).load().unwrap().unwrap();
    let bound = rebooted.bind().await.expect("bind again");
    let addr = bound.local_addr();
    let (shutdown, rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        bound
            .serve(async move {
                let _ = rx.await;
            })
            .await
    });
    let second = TestDaemon {
        addr,
        token,
        _dir: None,
        shutdown: Some(shutdown),
        task,
        hosts: None,
        installs: None,
    };

    let mut client = Client::connect(&second).await;
    client.hello().await;
    let restored = thread_summary(&mut client, &thread_id).await;
    assert!(
        restored.resume_at.is_some(),
        "the persisted schedule is visible before the next tick"
    );
    assert!(
        restored.limit.is_some(),
        "the limit record survives the restart"
    );

    second.stop().await;
}

/// Matches a request that does *not* carry `name`.
struct WithoutHeader(&'static str);

impl wiremock::Match for WithoutHeader {
    fn matches(&self, request: &wiremock::Request) -> bool {
        !request.headers.contains_key(self.0)
    }
}

async fn mock_proxy_catalog(server: &wiremock::MockServer) {
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, ResponseTemplate};

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(WithoutHeader("anthropic-version"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [
                {"id": "claude-sonnet-5", "owned_by": "anthropic"},
                {"id": "claude-opus-5", "owned_by": "anthropic"}
            ]
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("anthropic-version", "2023-06-01"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": "claude-sonnet-5", "type": "model"}]
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(404))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/auth-files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": []})))
        .mount(server)
        .await;
}

#[tokio::test]
async fn a_scheduled_resume_records_the_proxy_failover_choice() {
    let server = wiremock::MockServer::start().await;
    mock_proxy_catalog(&server).await;

    let reset_at = chrono::Utc::now() + chrono::Duration::milliseconds(200);
    let daemon = boot_with(
        resume_options(),
        FakeHarness::with_session_scripts(vec![limit_script(Some(reset_at)), resume_script()]),
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let profile = match client
        .request(ClientRequest::AddProxyProfile {
            profile: ProxyProfileDraft {
                name: "mock-failover".into(),
                base_url: server.uri(),
                management_key: Some("mgmt-secret".into()),
                api_key: Some("sk-client".into()),
                access_keys: Vec::new(),
                default: true,
            },
        })
        .await
        .expect("add proxy profile")
    {
        ResponseBody::ProxyProfile { profile } => profile,
        other => panic!("unexpected AddProxyProfile response: {other:?}"),
    };
    client
        .request(ClientRequest::SetProxyHarnessOverride {
            profile_id: profile.id.clone(),
            harness: HarnessKind::ClaudeCode,
            enabled: true,
            access_key: None,
        })
        .await
        .expect("enable proxy for Claude Code");
    client
        .request(ClientRequest::SetAutoResumePolicy {
            policy: AutoResumePolicy {
                failover: true,
                max_wait_ms: 3_600_000,
                prompt: "continue after the limit".into(),
                jitter_ms: 0,
            },
        })
        .await
        .expect("set policy");

    let summary = create_with_model(
        &mut client,
        host,
        "do the thing",
        HarnessKind::ClaudeCode,
        "claude-sonnet-5",
    )
    .await;
    let thread_id = summary.thread_id;

    client
        .wait_event(|event| matches!(event, Event::UsageLimitHit { .. }))
        .await;
    client.wait_for_turn_completed().await;
    client
        .wait_event(|event| matches!(event, Event::TurnStarted { .. }))
        .await;
    client.wait_for_turn_completed().await;

    let schedule = schedules(&mut client).await.remove(0);
    assert_eq!(schedule.state, ResumeState::Fired);
    let failover = schedule.failover.expect("a failover choice was recorded");
    assert_eq!(failover.model, "claude-opus-5");
    assert!(failover.reason.contains("same family"));

    let resumed = thread_summary(&mut client, &thread_id).await;
    assert_eq!(resumed.model, "claude-opus-5");

    daemon.stop().await;
}

/// Same catalogue as [`mock_proxy_catalog`], but the plain `/v1/models` read
/// is delayed so a test can observe what waits on it.
async fn mock_slow_proxy_catalog(server: &wiremock::MockServer, delay: Duration) {
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, ResponseTemplate};

    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(WithoutHeader("anthropic-version"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(delay)
                .set_body_json(json!({
                    "data": [
                        {"id": "claude-sonnet-5", "owned_by": "anthropic"},
                        {"id": "claude-opus-5", "owned_by": "anthropic"}
                    ]
                })),
        )
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1/models"))
        .and(header("anthropic-version", "2023-06-01"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "data": [{"id": "claude-sonnet-5", "type": "model"}]
        })))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(404))
        .mount(server)
        .await;
    Mock::given(method("GET"))
        .and(path("/v0/management/auth-files"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({"files": []})))
        .mount(server)
        .await;
}

/// A resume that is choosing a failover talks to the proxy. That HTTP call
/// must not hold the thread record lock: GetThread from another connection has
/// to answer while the proxy is still thinking. Before the fix the resume held
/// the lock across `pick_failover`, so this request waited out the whole delay.
#[tokio::test]
async fn a_slow_proxy_does_not_freeze_the_thread_it_resumes() {
    let server = wiremock::MockServer::start().await;
    let delay = Duration::from_secs(5);
    mock_slow_proxy_catalog(&server, delay).await;

    let reset_at = chrono::Utc::now() + chrono::Duration::hours(1);
    let daemon = boot_with(
        resume_options(),
        FakeHarness::with_session_scripts(vec![limit_script(Some(reset_at)), resume_script()]),
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut resumer = Client::connect(&daemon).await;
    resumer.hello().await;
    let thread_id = limited_thread_on_a_proxy(&mut resumer, host, &server).await;
    stable_policy(&mut resumer, true).await;

    let mut observer = Client::connect(&daemon).await;
    observer.hello().await;

    let resumed_thread = thread_id.clone();
    let resume = tokio::spawn(async move {
        resumer
            .request(ClientRequest::ResumeNow {
                thread_id: resumed_thread,
            })
            .await
    });

    // Let the resume reach the proxy call.
    tokio::time::sleep(Duration::from_millis(300)).await;

    let answer = tokio::time::timeout(
        Duration::from_secs(1),
        observer.request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: 0,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        }),
    )
    .await
    .expect("GetThread must not wait for the proxy")
    .expect("get thread");
    assert!(matches!(answer, ResponseBody::Thread { .. }));

    let fired = tokio::time::timeout(Duration::from_secs(20), resume)
        .await
        .expect("the resume finishes once the proxy answers")
        .expect("resume task")
        .expect("resume now");
    let ResponseBody::ResumeChanged {
        schedule: Some(schedule),
    } = fired
    else {
        panic!("unexpected ResumeNow response: {fired:?}");
    };
    assert_eq!(schedule.state, ResumeState::Fired);
    assert_eq!(
        thread_summary(&mut observer, &thread_id).await.model,
        "claude-opus-5"
    );

    daemon.stop().await;
}

/// A cancellation that lands while the resume is choosing a failover must win.
/// The resume only claims its attempt after the proxy answers, under the
/// thread lock and with a conditional ledger update, so a card the user
/// cancelled can never start a turn or switch the model.
#[tokio::test]
async fn cancelling_while_the_proxy_picks_a_failover_does_not_resume() {
    let server = wiremock::MockServer::start().await;
    let delay = Duration::from_secs(2);
    mock_slow_proxy_catalog(&server, delay).await;

    let reset_at = chrono::Utc::now() + chrono::Duration::hours(1);
    let daemon = boot_with(
        resume_options(),
        FakeHarness::with_session_scripts(vec![limit_script(Some(reset_at)), resume_script()]),
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut resumer = Client::connect(&daemon).await;
    resumer.hello().await;
    let thread_id = limited_thread_on_a_proxy(&mut resumer, host, &server).await;
    stable_policy(&mut resumer, true).await;

    let mut canceler = Client::connect(&daemon).await;
    canceler.hello().await;

    let resumed_thread = thread_id.clone();
    let resume = tokio::spawn(async move {
        resumer
            .request(ClientRequest::ResumeNow {
                thread_id: resumed_thread,
            })
            .await
    });

    // Let the resume reach the proxy call, then cancel it while it waits.
    tokio::time::sleep(Duration::from_millis(300)).await;
    match canceler
        .request(ClientRequest::CancelResume {
            thread_id: thread_id.clone(),
        })
        .await
        .expect("cancel resume")
    {
        ResponseBody::ResumeChanged {
            schedule: Some(schedule),
        } => assert_eq!(schedule.state, ResumeState::Cancelled),
        other => panic!("unexpected CancelResume response: {other:?}"),
    }

    let resumed = tokio::time::timeout(Duration::from_secs(20), resume)
        .await
        .expect("the paused resume finishes")
        .expect("resume task")
        .expect("resume now");
    match resumed {
        ResponseBody::ResumeChanged { schedule } => assert!(
            schedule.is_none(),
            "a cancelled resume reports no fired schedule: {schedule:?}"
        ),
        other => panic!("unexpected ResumeNow response: {other:?}"),
    }

    let quiet = tokio::time::timeout(
        Duration::from_millis(600),
        canceler.wait_event(|event| matches!(event, Event::TurnStarted { .. })),
    )
    .await;
    assert!(quiet.is_err(), "a cancelled resume must not start a turn");

    let cancelled = thread_summary(&mut canceler, &thread_id).await;
    assert_eq!(
        cancelled.model, "claude-sonnet-5",
        "a cancelled resume must not switch models"
    );
    assert_eq!(
        schedules(&mut canceler).await[0].state,
        ResumeState::Cancelled
    );

    daemon.stop().await;
}

/// The shared setup of the fail-over tests: a mock proxy serving two Claude
/// models, a Claude Code override through it and a policy that never fires on
/// its own (the reset is an hour away).
async fn limited_thread_on_a_proxy(
    client: &mut Client,
    host: HostId,
    server: &wiremock::MockServer,
) -> ThreadId {
    let profile = match client
        .request(ClientRequest::AddProxyProfile {
            profile: ProxyProfileDraft {
                name: "mock-failover".into(),
                base_url: server.uri(),
                management_key: Some("mgmt-secret".into()),
                api_key: Some("sk-client".into()),
                access_keys: Vec::new(),
                default: true,
            },
        })
        .await
        .expect("add proxy profile")
    {
        ResponseBody::ProxyProfile { profile } => profile,
        other => panic!("unexpected AddProxyProfile response: {other:?}"),
    };
    client
        .request(ClientRequest::SetProxyHarnessOverride {
            profile_id: profile.id.clone(),
            harness: HarnessKind::ClaudeCode,
            enabled: true,
            access_key: None,
        })
        .await
        .expect("enable proxy for Claude Code");
    stable_policy(client, false).await;
    let summary = create_with_model(
        client,
        host,
        "do the thing",
        HarnessKind::ClaudeCode,
        "claude-sonnet-5",
    )
    .await;
    client
        .wait_event(|event| matches!(event, Event::UsageLimitHit { .. }))
        .await;
    client.wait_for_turn_completed().await;
    summary.thread_id
}

#[tokio::test]
async fn a_limit_hit_thread_fails_over_now_to_the_default_or_a_chosen_model() {
    let server = wiremock::MockServer::start().await;
    mock_proxy_catalog(&server).await;

    let reset_at = chrono::Utc::now() + chrono::Duration::hours(1);
    let daemon = boot_with(
        resume_options(),
        FakeHarness::with_session_scripts(vec![limit_script(Some(reset_at)), resume_script()]),
    )
    .await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let thread_id = limited_thread_on_a_proxy(&mut client, host, &server).await;

    // The daemon names its default and every eligible alternative.
    let options = match client
        .request(ClientRequest::ListFailoverOptions {
            thread_id: thread_id.clone(),
        })
        .await
        .expect("list failover options")
    {
        ResponseBody::FailoverOptions { options } => options,
        other => panic!("unexpected ListFailoverOptions response: {other:?}"),
    };
    assert_eq!(options.current_model, "claude-sonnet-5");
    assert!(options.unavailable.is_none());
    assert_eq!(
        options.default.as_ref().map(|choice| choice.model.as_str()),
        Some("claude-opus-5")
    );
    assert_eq!(options.options.first(), options.default.as_ref());

    // A model the daemon did not offer is refused and nothing fires.
    let refused = client
        .request(ClientRequest::FailOver {
            thread_id: thread_id.clone(),
            model: Some("gpt-not-offered".into()),
            account: None,
        })
        .await
        .expect_err("an ineligible model is refused");
    assert_eq!(refused.code, rein_protocol::ProtoErrorCode::InvalidRequest);
    assert_eq!(
        schedules(&mut client).await.remove(0).state,
        ResumeState::Scheduled
    );

    // Choosing an eligible model fires the schedule now, an hour early.
    let changed = client
        .request(ClientRequest::FailOver {
            thread_id: thread_id.clone(),
            model: Some("claude-opus-5".into()),
            account: None,
        })
        .await
        .expect("fail over");
    let ResponseBody::ResumeChanged {
        schedule: Some(fired),
    } = changed
    else {
        panic!("unexpected FailOver response: {changed:?}");
    };
    assert_eq!(fired.state, ResumeState::Fired);
    assert_eq!(
        fired
            .failover
            .as_ref()
            .map(|failover| failover.model.as_str()),
        Some("claude-opus-5")
    );
    client
        .wait_event(|event| matches!(event, Event::TurnStarted { .. }))
        .await;
    client.wait_for_turn_completed().await;
    assert_eq!(
        thread_summary(&mut client, &thread_id).await.model,
        "claude-opus-5"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn fail_over_without_a_proxy_says_why_instead_of_guessing() {
    let reset_at = chrono::Utc::now() + chrono::Duration::hours(1);
    let daemon = boot_with(
        resume_options(),
        FakeHarness::with_session_scripts(vec![limit_script(Some(reset_at))]),
    )
    .await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    stable_policy(&mut client, false).await;
    let summary = create_with_model(
        &mut client,
        host,
        "do the thing",
        HarnessKind::ClaudeCode,
        "claude-sonnet-5",
    )
    .await;
    client
        .wait_event(|event| matches!(event, Event::UsageLimitHit { .. }))
        .await;
    client.wait_for_turn_completed().await;

    let options = match client
        .request(ClientRequest::ListFailoverOptions {
            thread_id: summary.thread_id.clone(),
        })
        .await
        .expect("list failover options")
    {
        ResponseBody::FailoverOptions { options } => options,
        other => panic!("unexpected ListFailoverOptions response: {other:?}"),
    };
    assert!(options.options.is_empty());
    assert!(options.default.is_none());
    assert!(
        options
            .unavailable
            .is_some_and(|reason| reason.contains("proxy"))
    );

    let refused = client
        .request(ClientRequest::FailOver {
            thread_id: summary.thread_id,
            model: None,
            account: None,
        })
        .await
        .expect_err("nothing to fail over to");
    assert_eq!(refused.code, rein_protocol::ProtoErrorCode::Conflict);
    daemon.stop().await;
}

#[tokio::test]
async fn an_edit_tool_call_reaches_the_client_with_its_diffstat() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let workspace = tempfile::tempdir().expect("temp workspace");
    // A file that already exists, so the stat is a real diff and not "all new".
    std::fs::write(workspace.path().join("notes.txt"), "keep\nold\n").unwrap();

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: workspace.path().display().to_string(),
            model: "fake-model".into(),
            prompt: "edit it [[write:notes.txt]]keep\nnew\nmore".into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread");

    let event = client
        .wait_event(|event| {
            matches!(
                event,
                Event::ToolCall { tool_call, .. }
                    if tool_call.status == rein_protocol::ToolCallStatus::Completed
            )
        })
        .await;
    let (_, Event::ToolCall { tool_call, .. }) = event else {
        unreachable!("filtered above");
    };
    // `old` became `new` and `more` was added: two lines in, one out.
    assert_eq!(
        tool_call.stats,
        Some(rein_protocol::ToolStats::Diff {
            added: 2,
            removed: 1
        })
    );
    daemon.stop().await;
}

#[tokio::test]
async fn turn_completed_carries_the_turns_change_set() {
    // The harness announces the edit, then waits for the test: the daemon
    // journals the announced tool call only after it captured the pre-turn
    // snapshot, so releasing the gate here is what makes the diff base the
    // file's pre-turn state instead of a race against a fixed sleep.
    let (harness, write_gate) = FakeHarness::new().with_write_gate();
    let daemon = boot_with(
        ThreadManagerOptions {
            settings: LifecycleSettings::default()
                .with_working_exit_grace(chrono::TimeDelta::milliseconds(80))
                .with_stale_bypass(chrono::TimeDelta::seconds(60)),
            tick_interval: Duration::from_millis(20),
            clock: None,
        },
        harness,
    )
    .await;
    let host = host_id_for(&daemon).await;
    let workspace = tempfile::tempdir().expect("temp workspace");

    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let result = client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: workspace.path().display().to_string(),
            model: "fake-model".into(),
            prompt: "make a note [[write:notes.txt]]hello from the fake harness".into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread");
    assert!(matches!(result, ResponseBody::ThreadCreated { .. }));

    client
        .wait_event(|event| {
            matches!(
                event,
                Event::ToolCall { tool_call, .. }
                    if tool_call.status == ToolCallStatus::Running
            )
        })
        .await;
    write_gate.release();

    let (_, event) = client
        .wait_event(|event| matches!(event, Event::TurnCompleted { .. }))
        .await;
    let Event::TurnCompleted { changes, .. } = event else {
        unreachable!();
    };
    let changes = changes.expect("the daemon computed a change set");
    assert_eq!(changes.files.len(), 1, "one file changed: {changes:?}");
    assert_eq!(changes.files[0].path, "notes.txt");
    assert_eq!(changes.files[0].added, 1);
    assert_eq!(
        std::fs::read_to_string(workspace.path().join("notes.txt")).expect("written"),
        "hello from the fake harness"
    );

    daemon.stop().await;
}

#[tokio::test]
async fn thread_summary_names_the_workspace_branch() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let workspace = tempfile::tempdir().expect("temp workspace");
    let status = std::process::Command::new("git")
        .args(["init", "-q", "-b", "main"])
        .arg(workspace.path())
        .status()
        .expect("run git init");
    assert!(status.success(), "git init failed");

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let result = client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: workspace.path().display().to_string(),
            model: "fake-model".into(),
            prompt: "name the branch".into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread");
    let ResponseBody::ThreadCreated { summary, .. } = result else {
        panic!("expected ThreadCreated");
    };
    assert_eq!(summary.branch.as_deref(), Some("main"));

    daemon.stop().await;
}

#[tokio::test]
async fn each_harness_toggle_chooses_an_access_key_over_the_wire() {
    use serde_json::json;
    use wiremock::matchers::{header, method, path};
    use wiremock::{Mock, ResponseTemplate};

    let main = ["main", "-access-", "key"].concat();
    let cheap = ["cheap", "-access-", "key"].concat();
    let server = wiremock::MockServer::start().await;
    for (key, model) in [(&main, "main-model"), (&cheap, "cheap-model")] {
        Mock::given(method("GET"))
            .and(path("/v1/models"))
            .and(header("authorization", format!("Bearer {key}").as_str()))
            .respond_with(
                ResponseTemplate::new(200).set_body_json(json!({"data": [{"id": model}]})),
            )
            .mount(&server)
            .await;
    }
    Mock::given(method("GET"))
        .and(path("/v1beta/models"))
        .respond_with(ResponseTemplate::new(404))
        .mount(&server)
        .await;
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let profile = match client
        .request(ClientRequest::AddProxyProfile {
            profile: ProxyProfileDraft {
                name: "home".into(),
                base_url: server.uri(),
                management_key: None,
                api_key: None,
                access_keys: vec![
                    rein_protocol::ProxyAccessKeyDraft {
                        label: "main".into(),
                        key: main.clone(),
                    },
                    rein_protocol::ProxyAccessKeyDraft {
                        label: "cheap".into(),
                        key: cheap.clone(),
                    },
                ],
                default: true,
            },
        })
        .await
        .expect("add proxy profile")
    {
        ResponseBody::ProxyProfile { profile } => profile,
        other => panic!("unexpected AddProxyProfile response: {other:?}"),
    };
    let rendered = serde_json::to_string(&profile).expect("json");
    assert!(!rendered.contains(&main) && !rendered.contains(&cheap));
    let cheap_id = profile
        .access_keys
        .iter()
        .find(|key| key.label == "cheap")
        .expect("cheap key")
        .id
        .clone();

    // An unknown key is refused; a known one is kept on the toggle.
    let refused = client
        .request(ClientRequest::SetProxyHarnessOverride {
            profile_id: profile.id.clone(),
            harness: HarnessKind::Opencode,
            enabled: true,
            access_key: Some("k-unknown".into()),
        })
        .await
        .expect_err("unknown key");
    assert_eq!(refused.code, ProtoErrorCode::InvalidRequest);
    let routed = match client
        .request(ClientRequest::SetProxyHarnessOverride {
            profile_id: profile.id.clone(),
            harness: HarnessKind::Opencode,
            enabled: true,
            access_key: Some(cheap_id.clone()),
        })
        .await
        .expect("choose the cheap key")
    {
        ResponseBody::ProxyProfile { profile } => profile,
        other => panic!("unexpected response: {other:?}"),
    };
    let toggle = routed
        .harnesses
        .iter()
        .find(|row| row.harness == HarnessKind::Opencode)
        .expect("opencode row");
    assert!(toggle.enabled);
    assert_eq!(toggle.access_key.as_deref(), Some(cheap_id.as_str()));

    // An unknown key's catalogue is refused rather than read as the first.
    let refused = client
        .request(ClientRequest::ListProxyModels {
            profile_id: profile.id.clone(),
            refresh: false,
            access_key: Some("k-unknown".into()),
        })
        .await
        .expect_err("unknown key");
    assert_eq!(refused.code, ProtoErrorCode::InvalidRequest);

    // Each key's catalogue, and the first key's when none is named.
    for (access_key, expected) in [
        (Some(cheap_id.clone()), "cheap-model"),
        (None, "main-model"),
    ] {
        match client
            .request(ClientRequest::ListProxyModels {
                profile_id: profile.id.clone(),
                refresh: true,
                access_key: access_key.clone(),
            })
            .await
            .expect("models")
        {
            ResponseBody::ProxyModels { catalog } => {
                assert_eq!(catalog.models[0].id, expected);
                assert!(catalog.access_key.is_some());
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }

    // A failover for this harness picks from its key's catalogue; an
    // unknown key is refused rather than read as the first.
    let pick = |access_key: Option<String>| ClientRequest::PickProxyFailover {
        profile_id: profile.id.clone(),
        current_model: "some-other-model".into(),
        policy: rein_protocol::ProxyFailoverPolicy::default(),
        access_key,
    };
    let refused = client
        .request(pick(Some("k-unknown".into())))
        .await
        .expect_err("unknown key");
    assert_eq!(refused.code, ProtoErrorCode::InvalidRequest);
    for (access_key, expected) in [
        (Some(cheap_id.clone()), "cheap-model"),
        (None, "main-model"),
    ] {
        match client.request(pick(access_key)).await.expect("pick") {
            ResponseBody::ProxyFailover { choice } => {
                assert_eq!(choice.expect("a choice").model, expected);
            }
            other => panic!("unexpected response: {other:?}"),
        }
    }

    // Removing the key sends the toggle back to the first key.
    let updated = match client
        .request(ClientRequest::UpdateProxyProfile {
            profile_id: profile.id.clone(),
            patch: rein_protocol::ProxyProfilePatch {
                remove_access_keys: vec![cheap_id],
                ..rein_protocol::ProxyProfilePatch::empty()
            },
        })
        .await
        .expect("remove key")
    {
        ResponseBody::ProxyProfile { profile } => profile,
        other => panic!("unexpected response: {other:?}"),
    };
    assert_eq!(updated.access_keys.len(), 1);
    let toggle = updated
        .harnesses
        .iter()
        .find(|row| row.harness == HarnessKind::Opencode)
        .expect("opencode row");
    assert!(toggle.enabled);
    assert_eq!(toggle.access_key, None);

    daemon.stop().await;
}

#[tokio::test]
async fn applying_proxy_overrides_drops_the_sessions_of_routed_harnesses() {
    let server = wiremock::MockServer::start().await;
    mock_proxy_catalog(&server).await;
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let profile = match client
        .request(ClientRequest::AddProxyProfile {
            profile: ProxyProfileDraft {
                name: "mock-apply".into(),
                base_url: server.uri(),
                management_key: Some("mgmt-secret".into()),
                api_key: Some("sk-client".into()),
                access_keys: Vec::new(),
                default: true,
            },
        })
        .await
        .expect("add proxy profile")
    {
        ResponseBody::ProxyProfile { profile } => profile,
        other => panic!("unexpected AddProxyProfile response: {other:?}"),
    };
    // The client sees where the override lands, and never the key.
    let claude = profile
        .harnesses
        .iter()
        .find(|routed| routed.harness == HarnessKind::ClaudeCode)
        .expect("claude row");
    assert_eq!(claude.config_path, "~/.claude/settings.json");
    assert!(claude.preview.iter().any(|line| line.value.is_none()));
    assert!(!format!("{:?}", claude.preview).contains("sk-client"));

    let summary = create_with_model(
        &mut client,
        host,
        "hello",
        HarnessKind::ClaudeCode,
        "claude-sonnet-5",
    )
    .await;
    client.wait_for_turn_completed().await;

    // Nothing is routed yet, so nothing restarts.
    let applied = |response| match response {
        ResponseBody::ProxyApplied {
            restarted,
            interrupted,
        } => (restarted, interrupted),
        other => panic!("unexpected ApplyProxyOverrides response: {other:?}"),
    };
    let (restarted, _) = applied(
        client
            .request(ClientRequest::ApplyProxyOverrides {
                profile_id: profile.id.clone(),
            })
            .await
            .expect("apply with no routed harness"),
    );
    assert!(restarted.is_empty());

    client
        .request(ClientRequest::SetProxyHarnessOverride {
            profile_id: profile.id.clone(),
            harness: HarnessKind::ClaudeCode,
            enabled: true,
            access_key: None,
        })
        .await
        .expect("enable proxy for Claude Code");
    let (restarted, interrupted) = applied(
        client
            .request(ClientRequest::ApplyProxyOverrides {
                profile_id: profile.id.clone(),
            })
            .await
            .expect("apply"),
    );
    assert_eq!(restarted, vec![summary.thread_id]);
    assert!(interrupted.is_empty());

    daemon.stop().await;
}

/// A limit hit whose turn never completes: the thread stays active while its
/// resume schedule comes due.
fn limit_while_active_script(
    reset_at: chrono::DateTime<chrono::Utc>,
) -> Vec<rein_harness::HarnessEvent> {
    let mut script = limit_script(Some(reset_at));
    script.pop();
    script
}

#[tokio::test]
async fn a_due_schedule_on_an_active_thread_waits_silently_without_a_duplicate_prompt() {
    let reset_at = chrono::Utc::now() + chrono::Duration::milliseconds(100);
    let daemon = boot_with(
        resume_options(),
        FakeHarness::with_session_scripts(vec![limit_while_active_script(reset_at)]),
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    stable_policy(&mut client, false).await;
    create_with_model(
        &mut client,
        host,
        "do the thing",
        HarnessKind::ClaudeCode,
        "claude-sonnet-5",
    )
    .await;
    client
        .wait_event(|event| matches!(event, Event::UsageLimitHit { .. }))
        .await;

    // Observe for 3.5 s: the schedule is due the whole time, the turn is active.
    let mut errors = 0;
    let mut prompts = 0;
    let _ = tokio::time::timeout(Duration::from_millis(3500), async {
        loop {
            let (_, event) = client.next_event().await;
            match event {
                Event::Error { .. } => errors += 1,
                Event::ItemCompleted {
                    item:
                        Item::Message {
                            role: MessageRole::User,
                            text,
                            ..
                        },
                    ..
                } if text.contains("usage limit reset") => prompts += 1,
                _ => {}
            }
        }
    })
    .await;
    assert!(
        errors <= 1,
        "an active thread must not emit an Error every tick, got {errors}"
    );
    assert_eq!(prompts, 0, "no duplicate resume prompt while active");
    daemon.stop().await;
}

#[tokio::test]
async fn a_message_appended_to_an_active_turn_replaces_the_stale_schedule() {
    let reset_at = chrono::Utc::now() + chrono::Duration::hours(1);
    let daemon = boot_with(
        resume_options(),
        FakeHarness::with_session_scripts(vec![limit_while_active_script(reset_at)]),
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    stable_policy(&mut client, false).await;
    let summary = create_with_model(
        &mut client,
        host,
        "do the thing",
        HarnessKind::ClaudeCode,
        "claude-sonnet-5",
    )
    .await;
    client
        .wait_event(|event| matches!(event, Event::UsageLimitHit { .. }))
        .await;
    assert_eq!(
        schedules(&mut client).await[0].state,
        ResumeState::Scheduled
    );

    client
        .request(ClientRequest::SendMessage {
            thread_id: summary.thread_id.clone(),
            text: "new instructions".into(),
            attachments: Vec::new(),
            steer: false,
            turn_id: None,
            client_message_id: None,
        })
        .await
        .expect("send message");

    assert_eq!(
        schedules(&mut client).await[0].state,
        ResumeState::Cancelled,
        "a new message supersedes the stale resume"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_fixture_coding_agent_writes_the_generated_thread_title() {
    let support = tempfile::tempdir().expect("support dir");
    // The fixture records its argv and stdin beside itself, so run a copy in
    // the temp directory rather than the one in the repo.
    let fixture = support.path().join("fake-title-agent.sh");
    std::fs::copy(
        std::path::Path::new(env!("CARGO_MANIFEST_DIR")).join("tests/fixtures/fake-title-agent.sh"),
        &fixture,
    )
    .expect("copy fixture");
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        std::fs::set_permissions(&fixture, std::fs::Permissions::from_mode(0o755)).expect("chmod");
    }
    let service = Arc::new(
        rein_daemon::text_generation::TextGenerationService::open(support.path())
            .expect("open text generation")
            .with_file_keys()
            .expect("file keys")
            .with_agent_install(HarnessKind::ClaudeCode, &fixture),
    );
    service
        .set_settings(TextGenerationSettings {
            title: TitleModelSetting {
                mode: TitleModelMode::CodingAgent,
                harness: Some(HarnessKind::ClaudeCode),
                generator_id: None,
                model: None,
            },
            source_control: Default::default(),
        })
        .await
        .expect("select the coding agent");
    let daemon = boot_inner_with_text_generation(
        ThreadManagerOptions::default(),
        FakeHarness::new(),
        true,
        Some(service),
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::Subscribe {
            watch_damaged_threads: None,
            since_boot_id: None,
            topics: vec![Topic::All],
            since_seq: None,
            accepts_snapshot: false,
            thread_ids: None,
        })
        .await
        .expect("subscribe");
    let summary = create_with_host(
        &mut client,
        host,
        "Fix the flaky auth test",
        HarnessKind::ClaudeCode,
    )
    .await;
    assert_eq!(summary.title, "Fix the flaky auth test");
    let thread_id = summary.thread_id.clone();

    client
        .wait_event(|event| {
            matches!(
                event,
                Event::ThreadUpserted(summary)
                    if summary.thread_id == thread_id && summary.title == "Fixture title"
            )
        })
        .await;

    // Read the row back through the protocol as the authoritative check.
    let renamed = thread_summary(&mut client, &summary.thread_id).await;
    assert_eq!(renamed.title, "Fixture title");
    daemon.stop().await;
}

/// A test daemon may never start the host's own `claude` or `codex`.
///
/// A fake `claude` is put first on `PATH`; an ordinary thread must create,
/// keep its first-line title and never run it.
#[cfg(unix)]
#[tokio::test]
async fn an_ordinary_thread_never_starts_the_hosts_coding_agent() {
    use std::os::unix::fs::PermissionsExt;

    let fake_bin = tempfile::tempdir().expect("fake bin");
    let marker = fake_bin.path().join("invoked");
    let script = fake_bin.path().join("claude");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ntouch '{}'\nprintf 'a title from the host\\n'\n",
            marker.display()
        ),
    )
    .expect("write the fake claude");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    // PATH is process-global, so this test runs alone while it is changed and
    // a guard puts the old value back even if an assertion panics. An async
    // mutex because the test awaits the daemon while it holds the lock.
    static PATH_LOCK: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _path_lock = PATH_LOCK.lock().await;
    struct RestorePath(Option<std::ffi::OsString>);
    impl Drop for RestorePath {
        fn drop(&mut self) {
            if let Some(path) = self.0.take() {
                // SAFETY: the lock above serializes PATH changes in this test
                // binary, and the value is the one this test replaced.
                unsafe { std::env::set_var("PATH", path) };
            }
        }
    }
    let original = std::env::var_os("PATH").unwrap_or_default();
    let mut paths = vec![fake_bin.path().to_path_buf()];
    paths.extend(std::env::split_paths(&original));
    let joined = std::env::join_paths(paths).expect("join PATH");
    let _restore = RestorePath(Some(original));
    // SAFETY: see the guard above.
    unsafe { std::env::set_var("PATH", &joined) };

    let daemon = boot_isolated().await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let summary = create_with_host(
        &mut client,
        host,
        "Keep this title",
        HarnessKind::ClaudeCode,
    )
    .await;
    // A title job that wrongly fell back to the host's claude would start it
    // immediately; this is ample time for the marker to appear.
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert!(!marker.exists(), "a test daemon started the host's claude");
    let read_back = thread_summary(&mut client, &summary.thread_id).await;
    assert_eq!(read_back.title, "Keep this title");
    daemon.stop().await;
}

/// A Codex thread in Coding-agent mode keeps its first-line title and never
/// starts Codex: rein does not use Codex as a title backend.
#[cfg(unix)]
#[tokio::test]
async fn a_codex_thread_keeps_its_first_line_and_never_starts_codex() {
    use std::os::unix::fs::PermissionsExt;

    let support = tempfile::tempdir().expect("support dir");
    let marker = support.path().join("codex-started");
    let script = support.path().join("codex");
    std::fs::write(
        &script,
        format!(
            "#!/bin/sh\ntouch '{}'\nprintf 'Codex title\\n'\n",
            marker.display()
        ),
    )
    .expect("write the fake codex");
    std::fs::set_permissions(&script, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let service = Arc::new(
        rein_daemon::text_generation::TextGenerationService::open(support.path())
            .expect("open text generation")
            .with_file_keys()
            .expect("file keys")
            // Even an explicit install cannot make Codex a title backend.
            .with_agent_install(HarnessKind::Codex, &script),
    );
    service
        .set_settings(TextGenerationSettings {
            title: TitleModelSetting::default(),
            source_control: Default::default(),
        })
        .await
        .expect("coding agent mode");
    let daemon = boot_inner_with_text_generation(
        ThreadManagerOptions::default(),
        FakeHarness::new().with_kind(HarnessKind::Codex),
        true,
        Some(service),
    )
    .await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let summary = create_with_host(&mut client, host, "Keep this title", HarnessKind::Codex).await;
    assert_eq!(summary.title, "Keep this title");
    // A wrongly used Codex backend would start immediately; this is ample time.
    tokio::time::sleep(Duration::from_millis(750)).await;
    assert!(
        !marker.exists(),
        "a Codex thread started Codex for its title"
    );
    let read_back = thread_summary(&mut client, &summary.thread_id).await;
    assert_eq!(read_back.title, "Keep this title");
    daemon.stop().await;
}

#[tokio::test]
async fn provider_tests_and_prompt_enhancement_do_not_block_the_connection() {
    use rein_protocol::{TextGeneratorDraft, TextGeneratorKind};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, ResponseTemplate};

    let server = wiremock::MockServer::start().await;
    Mock::given(method("POST"))
        .and(path("/v1/chat/completions"))
        .respond_with(
            ResponseTemplate::new(200)
                .set_delay(Duration::from_secs(1))
                .set_body_json(serde_json::json!({
                    "choices": [{ "message": { "content": "ok" } }]
                })),
        )
        .mount(&server)
        .await;

    let support = tempfile::tempdir().expect("support dir");
    let service = Arc::new(
        rein_daemon::text_generation::TextGenerationService::open(support.path())
            .expect("open text generation")
            .with_file_keys()
            .expect("file keys"),
    );
    let generator = service
        .add_generator(TextGeneratorDraft {
            name: "Slow local".into(),
            kind: TextGeneratorKind::OpenAiCompatible,
            base_url: format!("{}/v1", server.uri()),
            model: "tiny-model".into(),
            api_key: None,
        })
        .await
        .expect("add generator");
    let daemon = boot_inner_with_text_generation(
        ThreadManagerOptions::default(),
        FakeHarness::new(),
        true,
        Some(Arc::clone(&service)),
    )
    .await;

    let mut client = Client::connect(&daemon).await;
    assert!(matches!(
        client.hello().await,
        ResponseBody::Hello {
            prompt_enhancement: true,
            ..
        }
    ));
    let test_id = client
        .send(ClientRequest::TestTextGenerator {
            generator_id: generator.id.clone(),
            model: None,
        })
        .await;
    let enhance_id = client
        .send(ClientRequest::EnhancePrompt {
            review_guide: None,
            prompt: "rewrite this".into(),
            instructions: "Keep it concise.".into(),
            harness: HarnessKind::Codex,
            model: "tiny-model".into(),
            generator_id: Some(generator.id),
        })
        .await;
    let list_id = client.send(ClientRequest::ListHosts).await;

    let mut order = Vec::new();
    let mut report_ok = None;
    while order.len() < 3 {
        if let ServerFrame::Response { id, result } = client.read_frame().await {
            match id {
                id if id == test_id => {
                    let body = result.expect("test result");
                    match body {
                        ResponseBody::TextGeneratorTested { report } => {
                            report_ok = Some(report.ok);
                        }
                        other => panic!("unexpected test response: {other:?}"),
                    }
                    order.push("test");
                }
                id if id == enhance_id => {
                    assert!(matches!(
                        result.expect("rewrite"),
                        ResponseBody::PromptEnhanced { text } if text == "ok"
                    ));
                    order.push("enhance");
                }
                id if id == list_id => {
                    result.expect("hosts result");
                    order.push("hosts");
                }
                other => panic!("unexpected response id {other}"),
            }
        }
    }
    assert_eq!(
        order[0], "hosts",
        "pending generation must not hold the read loop"
    );
    assert_eq!(report_ok, Some(true));
    daemon.stop().await;
}

#[tokio::test]
async fn an_issue_write_checks_ownership_against_the_checkouts_not_a_cache() {
    use rein_protocol::issues::{ForgeIssueFilter, ForgeIssueUpdate};
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "login": "alice",
            "name": "Alice"
        })))
        .mount(&server)
        .await;
    // A read populates the ownership cache. A write after this must not
    // reuse it.
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&server)
        .await;
    // The fork's parent reads fine but no checkout owns it, so it is
    // read-only.
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/parent/widget/issues"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/parent/widget/issues/4"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "number": 4,
            "title": "Upstream report",
            "state": "open",
            "user": {"login": "carol"},
            "comments": 0,
            "created_at": "2026-04-01T00:00:00Z",
            "updated_at": "2026-04-01T00:00:00Z",
            "html_url": "https://example.test/parent/widget/issues/4"
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/parent/widget/issues/4/timeline"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!([])))
        .mount(&server)
        .await;

    let repo_dir = tempfile::tempdir().expect("repo");
    git_in(repo_dir.path(), &["init", "-b", "main"]);
    git_in(
        repo_dir.path(),
        &[
            "remote",
            "add",
            "upstream",
            &format!("{}/parent/widget.git", server.uri()),
        ],
    );
    git_in(
        repo_dir.path(),
        &[
            "remote",
            "add",
            "origin",
            &format!("{}/acme/widget.git", server.uri()),
        ],
    );

    // The mock server stands in for a forge host the daemon knows, so its
    // URL is what the checkout's remotes name and what ownership compares.
    let data_dir = tempfile::tempdir().expect("data dir");
    std::fs::write(
        data_dir.path().join(rein_daemon::forge::HOSTS_FILE),
        serde_json::to_vec(&serde_json::json!({
            "hosts": [{
                "host": "127.0.0.1",
                "forge": "github",
                "base_url": server.uri()
            }]
        }))
        .expect("host config"),
    )
    .expect("write host config");
    let daemon = boot_in_dir(
        data_dir,
        ThreadManagerOptions::default(),
        FakeHarness::new(),
        false,
        None,
        None,
    )
    .await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let account = match client
        .request(ClientRequest::ForgeAddAccount {
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            token: "fixture-token".into(),
            username: None,
            source: ForgeCredentialSource::Pat,
            repository: None,
        })
        .await
        .expect("add the forge account")
    {
        ResponseBody::ForgeAccount { account } => account,
        other => panic!("unexpected account response: {other:?}"),
    };
    let project = match client
        .request(ClientRequest::AddProject {
            host: host.clone(),
            source: rein_protocol::ProjectSource::Existing {
                path: repo_dir.path().to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the checkout")
    {
        ResponseBody::Project { project } => project,
        other => panic!("unexpected project response: {other:?}"),
    };

    let repo = |owner: &str| rein_protocol::ForgeRepoRef {
        forge: ForgeKind::GitHub,
        base_url: server.uri(),
        owner: owner.into(),
        repo: "widget".into(),
    };
    client
        .request(ClientRequest::ForgeListIssues {
            account_id: Some(account.account_id.clone()),
            repo: repo("acme"),
            filter: ForgeIssueFilter::Open,
            page: 1,
            query: None,
        })
        .await
        .expect("the designated repository lists");

    // A repository no project checks out still reads, and says it is
    // read-only so the page can refuse writes before the request.
    let unowned_page = client
        .request(ClientRequest::ForgeListIssues {
            account_id: Some(account.account_id.clone()),
            repo: repo("parent"),
            filter: ForgeIssueFilter::Open,
            page: 1,
            query: None,
        })
        .await
        .expect("an unowned repository still reads");
    match unowned_page {
        ResponseBody::ForgeIssues { read_only, .. } => {
            assert!(read_only, "the parent repository is not ours to write");
        }
        other => panic!("unexpected list response: {other:?}"),
    }
    let unowned_issue = client
        .request(ClientRequest::ForgeGetIssue {
            account_id: Some(account.account_id.clone()),
            repo: repo("parent"),
            number: 4,
        })
        .await
        .expect("an unowned issue still reads");
    match unowned_issue {
        ResponseBody::ForgeIssue { read_only, .. } => {
            assert!(read_only, "the parent repository is not ours to write");
        }
        other => panic!("unexpected issue response: {other:?}"),
    }

    // A fork checkout designates its `origin`, never its `upstream`.
    let comment = client
        .request(ClientRequest::ForgeCommentIssue {
            account_id: Some(account.account_id.clone()),
            repo: repo("parent"),
            number: 4,
            body: "Should be refused".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(comment.code, ProtoErrorCode::Forbidden);
    let update = client
        .request(ClientRequest::ForgeUpdateIssue {
            account_id: Some(account.account_id.clone()),
            repo: repo("parent"),
            number: 4,
            update: ForgeIssueUpdate {
                title: Some("Should be refused".into()),
                ..ForgeIssueUpdate::default()
            },
        })
        .await
        .unwrap_err();
    assert_eq!(update.code, ProtoErrorCode::Forbidden);
    let create = client
        .request(ClientRequest::ForgeCreateIssue {
            account_id: Some(account.account_id.clone()),
            repo: repo("parent"),
            issue: rein_protocol::NewIssue {
                title: "Should be refused".into(),
                ..rein_protocol::NewIssue::default()
            },
        })
        .await
        .unwrap_err();
    assert_eq!(create.code, ProtoErrorCode::Forbidden);

    // The read above cached a positive answer for acme. Moving origin to a
    // fork must refuse the very next write, not 30 seconds later.
    git_in(
        repo_dir.path(),
        &[
            "remote",
            "set-url",
            "origin",
            &format!("{}/moved/widget.git", server.uri()),
        ],
    );
    let moved = client
        .request(ClientRequest::ForgeCommentIssue {
            account_id: Some(account.account_id.clone()),
            repo: repo("acme"),
            number: 4,
            body: "Should be refused".into(),
        })
        .await
        .unwrap_err();
    assert_eq!(moved.code, ProtoErrorCode::Forbidden);

    // Removing the project must also take effect at once.
    client
        .request(ClientRequest::RemoveProject {
            host,
            project_id: project.id,
        })
        .await
        .expect("remove the project");
    let removed = client
        .request(ClientRequest::ForgeUpdateIssue {
            account_id: Some(account.account_id.clone()),
            repo: repo("acme"),
            number: 4,
            update: ForgeIssueUpdate {
                title: Some("Should be refused".into()),
                ..ForgeIssueUpdate::default()
            },
        })
        .await
        .unwrap_err();
    assert_eq!(removed.code, ProtoErrorCode::Forbidden);

    let writes = server
        .received_requests()
        .await
        .expect("recorded requests")
        .into_iter()
        .filter(|request| request.method.as_str() != "GET")
        .collect::<Vec<_>>();
    assert!(writes.is_empty(), "no tracker write was sent: {writes:?}");

    daemon.stop().await;
}

#[tokio::test]
async fn opening_a_linear_issue_reads_it_once() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    // One document serves the viewer connect and the issue detail alike;
    // GraphQL clients read only the keys they asked for.
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "viewer": {
                    "name": "Acme",
                    "email": "alice@example.test",
                    "organization": {"name": "Acme"}
                },
                "issue": {
                    "id": "iss_1",
                    "identifier": "ENG-1",
                    "title": "Rate limit the import",
                    "description": "Imports hammer the API.",
                    "createdAt": "2026-01-01T00:00:00Z",
                    "updatedAt": "2026-01-02T00:00:00Z",
                    "url": "https://linear.app/acme/issue/ENG-1",
                    "state": {"name": "In Progress", "type": "started"},
                    "team": {"id": "team_1", "key": "ENG"},
                    "assignee": null,
                    "labels": {"nodes": []},
                    "comments": {
                        "nodes": [],
                        "pageInfo": {"hasNextPage": false, "endCursor": null}
                    },
                    "attachments": {"nodes": []}
                }
            }
        })))
        .mount(&server)
        .await;

    let daemon = boot_with_linear_endpoint(format!("{}/graphql", server.uri())).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let account = match client
        .request(ClientRequest::LinearConnect {
            api_key: "fixture-linear-key".into(),
        })
        .await
        .expect("connect Linear")
    {
        ResponseBody::LinearAccounts { accounts } => {
            accounts.into_iter().next().expect("one connected account")
        }
        other => panic!("unexpected connect response: {other:?}"),
    };

    // Linear's capabilities travel separately so the forge list keeps its old
    // shape for clients built before the field existed.
    match client
        .request(ClientRequest::ForgeListAccounts)
        .await
        .expect("list accounts")
    {
        ResponseBody::ForgeAccounts {
            capabilities,
            linear,
            ..
        } => {
            assert_eq!(capabilities, rein_forge::capability_entries(false));
            let linear = linear.expect("Linear's row is in its own field");
            assert!(linear.issues.read);
            assert!(!linear.issues.write);
        }
        other => panic!("unexpected accounts response: {other:?}"),
    }
    let before = server.received_requests().await.expect("recorded").len();
    let opened = client
        .request(ClientRequest::LinearGetIssue {
            account_id: account.account_id.clone(),
            issue_id: "iss_1".into(),
            comments_after: None,
        })
        .await
        .expect("open the issue");
    match opened {
        ResponseBody::LinearIssue { issue, read_only } => {
            assert_eq!(issue.summary.identifier, "ENG-1");
            // No project owns this team, so the page says read-only.
            assert!(read_only);
        }
        other => panic!("unexpected issue response: {other:?}"),
    }
    let requests = server.received_requests().await.expect("recorded");
    assert_eq!(
        requests.len() - before,
        1,
        "opening an issue must read the tracker once: {:?}",
        requests
            .iter()
            .map(|request| request.url.as_str())
            .collect::<Vec<_>>()
    );

    daemon.stop().await;
}

#[tokio::test]
async fn a_linear_team_another_project_uses_stays_writable_after_one_is_removed() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    // One superset response serves the connect, team list, ownership and
    // comment documents; GraphQL clients read only the keys they asked for.
    Mock::given(method("POST"))
        .and(path("/graphql"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "data": {
                "viewer": {
                    "name": "Acme",
                    "email": "alice@example.test",
                    "organization": {"name": "Acme"}
                },
                "teams": {"nodes": [{"id": "team_1", "key": "ENG", "name": "Engineering"}]},
                "issue": {"id": "iss_1", "team": {"id": "team_1"}},
                "commentCreate": {
                    "success": true,
                    "comment": {
                        "id": "c_1",
                        "body": "On it.",
                        "createdAt": "2026-01-03T00:00:00Z",
                        "updatedAt": null,
                        "user": {"displayName": "Alice"}
                    }
                }
            }
        })))
        .mount(&server)
        .await;

    let daemon = boot_with_linear_endpoint(format!("{}/graphql", server.uri())).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let host = host_id_for(&daemon).await;

    let account = match client
        .request(ClientRequest::LinearConnect {
            api_key: "fixture-linear-key".into(),
        })
        .await
        .expect("connect Linear")
    {
        ResponseBody::LinearAccounts { accounts } => {
            accounts.into_iter().next().expect("one connected account")
        }
        other => panic!("unexpected connect response: {other:?}"),
    };

    let first_dir = tempfile::tempdir().expect("first workspace");
    let second_dir = tempfile::tempdir().expect("second workspace");
    let mut project_ids = Vec::new();
    for dir in [&first_dir, &second_dir] {
        let project = match client
            .request(ClientRequest::AddProject {
                host: host.clone(),
                source: rein_protocol::ProjectSource::Existing {
                    path: dir.path().to_string_lossy().into_owned(),
                },
                name: None,
            })
            .await
            .expect("register the workspace")
        {
            ResponseBody::Project { project } => project,
            other => panic!("unexpected project response: {other:?}"),
        };
        project_ids.push(project.id);
    }

    // Both projects use the same team; the first mapping is the one that will
    // be removed, so a check that stops at the first mapping goes stale.
    for project_id in &project_ids {
        client
            .request(ClientRequest::LinearSetProjectTeam {
                project_id: project_id.clone(),
                team: Some(LinearProjectTeam {
                    project_id: project_id.clone(),
                    account_id: account.account_id.clone(),
                    team_id: "team_1".into(),
                    team_key: "ENG".into(),
                    team_name: "Engineering".into(),
                }),
            })
            .await
            .expect("attach the team");
    }
    client
        .request(ClientRequest::RemoveProject {
            host,
            project_id: project_ids[0].clone(),
        })
        .await
        .expect("remove the first project");

    match client
        .request(ClientRequest::LinearCommentIssue {
            account_id: account.account_id.clone(),
            issue_id: "iss_1".into(),
            body: "On it.".into(),
        })
        .await
    {
        Ok(ResponseBody::LinearIssueCommentPosted { comment }) => {
            assert_eq!(comment.body, "On it.");
        }
        other => panic!("the second project still makes the team writable: {other:?}"),
    }

    daemon.stop().await;
}

#[tokio::test]
async fn a_large_editor_read_is_delivered_whole_on_the_plain_path() {
    // The plain loopback WebSocket has no transport frame bound. The session
    // limit is chosen by the request handler from the connection's origin, so
    // a read whose escaped JSON is over one secure frame must still arrive
    // whole here; only a regression that always applies the secure bound would
    // omit it.
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let content = "\"".repeat(400 * 1024);
    std::fs::write(workspace.path().join("big.txt"), &content).expect("write");
    let workspace_path = workspace
        .path()
        .to_str()
        .expect("utf-8 workspace")
        .to_owned();

    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    client
        .request(ClientRequest::AddProject {
            host: host.clone(),
            source: rein_protocol::ProjectSource::Existing {
                path: workspace_path.clone(),
            },
            name: None,
        })
        .await
        .expect("authorise the workspace");

    let response = client
        .request(ClientRequest::FsRead {
            host,
            workspace: workspace_path,
            path: "big.txt".into(),
            bytes_base64: false,
            max_bytes: None,
        })
        .await
        .expect("read");
    match response {
        ResponseBody::FsFile { file } => {
            assert!(file.content_omitted.is_none());
            assert_eq!(file.content.as_deref(), Some(content.as_str()));
        }
        other => panic!("unexpected read response: {other:?}"),
    }

    daemon.stop().await;
}

/// A probe starts a third-party process and can take seconds. Another request
/// on the same connection must be answered while it is in flight.
#[cfg(unix)]
#[tokio::test]
async fn a_slow_acp_probe_does_not_block_the_connection() {
    let daemon = boot_isolated().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let dir = tempfile::tempdir().expect("probe dir");
    let marker = dir.path().join("started");
    let gate = dir.path().join("gate");
    let mut env = std::collections::BTreeMap::new();
    env.insert("REIN_TEST_MARKER".to_owned(), marker.display().to_string());
    env.insert("REIN_TEST_GATE".to_owned(), gate.display().to_string());
    let added = client
        .request(ClientRequest::AddAcpAgent {
            agent: rein_protocol::AcpAgentSpec {
                id: "slow".into(),
                name: "Slow agent".into(),
                command: "sh".into(),
                // Parks inside the command until the test releases the gate, so
                // the probe is provably still pending.
                args: vec![
                    "-c".into(),
                    "touch \"$REIN_TEST_MARKER\"; while [ ! -f \"$REIN_TEST_GATE\" ]; do sleep 0.02; done"
                        .into(),
                ],
                env,
                working_dir: rein_protocol::AcpWorkingDir::ThreadWorkspace,
            },
        })
        .await;
    assert!(
        matches!(added, Ok(ResponseBody::AcpAgent { .. })),
        "configure the agent: {added:?}"
    );

    let probe_id = client
        .send(ClientRequest::ProbeAcpAgent { id: "slow".into() })
        .await;
    tokio::time::timeout(EVENT_TIMEOUT, async {
        while !marker.exists() {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("the probe starts the command");

    // A plain read on the same socket must answer without waiting for the
    // probe's handshake, which is still parked in the command.
    let listed = tokio::time::timeout(
        Duration::from_secs(5),
        client.request(ClientRequest::ListAcpAgents),
    )
    .await
    .expect("another request answers while the probe is pending");
    assert!(
        matches!(listed, Ok(ResponseBody::AcpAgents { .. })),
        "{listed:?}"
    );
    assert!(!gate.exists(), "the probe was still pending");

    std::fs::write(&gate, b"go").expect("release the probe");
    let probe = tokio::time::timeout(EVENT_TIMEOUT, client.response(probe_id))
        .await
        .expect("the probe answers once it is released");
    assert!(
        matches!(probe, Ok(ResponseBody::AcpAgentProbe { .. })),
        "{probe:?}"
    );

    daemon.stop().await;
}

/// A workspace on `main` whose `origin` looks like GitHub and pushes to a
/// local bare repository, so opening a PR never touches the network.
fn forge_workspace() -> (tempfile::TempDir, tempfile::TempDir) {
    let workspace = tempfile::tempdir().expect("workspace");
    let remote = tempfile::tempdir().expect("remote");
    let status = std::process::Command::new("git")
        .arg("init")
        .arg("--bare")
        .arg(remote.path())
        .output()
        .expect("init the bare remote");
    assert!(status.status.success(), "the bare remote must exist");
    git_in(workspace.path(), &["init", "-b", "main"]);
    git_in(
        workspace.path(),
        &["config", "user.email", "test@example.com"],
    );
    git_in(workspace.path(), &["config", "user.name", "Test"]);
    std::fs::write(workspace.path().join("README.md"), "test\n").expect("write a file");
    git_in(workspace.path(), &["add", "README.md"]);
    git_in(workspace.path(), &["commit", "-m", "initial"]);
    git_in(
        workspace.path(),
        &["remote", "add", "origin", "https://github.com/acme/widget"],
    );
    git_in(
        workspace.path(),
        &[
            "config",
            "remote.origin.pushurl",
            &remote.path().display().to_string(),
        ],
    );
    (workspace, remote)
}

/// Boots a daemon whose data directory already holds one GitHub account that
/// points at `forge_base`.
async fn boot_with_forge_account(forge_base: &str) -> (TestDaemon, tempfile::TempDir) {
    let dir = tempfile::tempdir().expect("tempdir");
    let accounts = serde_json::json!([{
        "account_id": "acct_1",
        "forge": "github",
        "base_url": forge_base,
        "username": "alice",
        "display_name": null,
        "scopes": [],
        "source": "pat",
        "created_at": "2026-01-01T00:00:00Z",
    }]);
    std::fs::write(
        dir.path().join("forge-accounts.json"),
        serde_json::to_vec(&accounts).expect("accounts"),
    )
    .expect("write accounts");
    std::fs::write(
        dir.path().join("forge-hosts.json"),
        serde_json::to_vec(&serde_json::json!({
            "hosts": [{"host": "github.com", "forge": "github", "base_url": forge_base}]
        }))
        .expect("hosts"),
    )
    .expect("write hosts");
    rein_transport::keys::write_secret_file(&dir.path().join("forge-token-acct_1"), b"test-token")
        .expect("store the token");

    let config = Config {
        data_dir: dir.path().to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    };
    let daemon = DaemonBuilder::new(config)
        .without_title_agents()
        .with_harness_registry(Arc::new(OfflineRegistry))
        .with_update_runner(Arc::new(RefusingRunner))
        .with_lifecycle(ThreadManagerOptions {
            tick_interval: Duration::from_millis(20),
            ..ThreadManagerOptions::default()
        })
        .with_catalog(Arc::new(
            rein_daemon::harnesses::StaticHarnessCatalog::with(Arc::new(FakeHarness::new())),
        ))
        .build()
        .await
        .expect("build daemon");
    let token = TokenStore::new(dir.path())
        .load()
        .expect("read token")
        .expect("token exists");
    let bound = daemon.bind().await.expect("bind daemon");
    let addr = bound.local_addr();
    let (shutdown, rx) = oneshot::channel();
    let task = tokio::spawn(async move {
        bound
            .serve(async move {
                let _ = rx.await;
            })
            .await
    });
    (
        TestDaemon {
            addr,
            token,
            _dir: None,
            shutdown: Some(shutdown),
            task,
            hosts: None,
            installs: None,
        },
        dir,
    )
}

#[tokio::test]
async fn opening_a_pr_from_a_thread_links_it() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let pr = serde_json::json!({
        "number": 7,
        "title": "Add PR watch",
        "state": "open",
        "merged": false,
        "merged_at": null,
        "draft": false,
        "user": {"login": "alice"},
        "head": {"ref": "main", "sha": "sha-1", "repo": {"full_name": "acme/widget"}},
        "base": {"ref": "main", "sha": "base"},
        "updated_at": "2026-01-01T00:00:01Z",
        "html_url": "https://github.com/acme/widget/pull/7",
        "body": "",
        "mergeable": true,
        "additions": 1,
        "deletions": 0,
        "changed_files": 1,
        "commits": 1,
        "created_at": "2026-01-01T00:00:00Z"
    });
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .respond_with(ResponseTemplate::new(201).set_body_json(pr.clone()))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr))
        .mount(&server)
        .await;

    let (daemon, _data_dir) = boot_with_forge_account(&server.uri()).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let host = host_id_for(&daemon).await;
    let (workspace, _remote) = forge_workspace();

    let created = client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: workspace.path().display().to_string(),
            model: "fake-model".into(),
            prompt: "first".into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread");
    let summary = match created {
        ResponseBody::ThreadCreated { summary, .. } => summary,
        other => panic!("unexpected CreateThread response: {other:?}"),
    };

    let repo = rein_protocol::ForgeRepoRef {
        forge: rein_protocol::ForgeKind::GitHub,
        base_url: server.uri(),
        owner: "acme".into(),
        repo: "widget".into(),
    };
    let opened = client
        .request(ClientRequest::ForgeOpenPr {
            long_push: false,
            thread_id: summary.thread_id.clone(),
            repo: Some(repo.clone()),
            title: "Add PR watch".into(),
            body: String::new(),
            base: "main".into(),
            draft: false,
            expect: None,
        })
        .await
        .expect("open the PR");
    match opened {
        ResponseBody::ForgePrOpened { pr } => assert_eq!(pr.summary.number, 7),
        other => panic!("unexpected ForgeOpenPr response: {other:?}"),
    }

    let listed = client
        .request(ClientRequest::ListThreadPullRequests {
            thread_id: summary.thread_id.clone(),
        })
        .await
        .expect("list the thread's pull requests");
    match listed {
        ResponseBody::ThreadPullRequests { pulls, .. } => {
            assert_eq!(pulls.len(), 1, "opening a PR must link it: {pulls:?}");
            assert_eq!(pulls[0].number, 7);
            assert_eq!(pulls[0].repo, repo);
            assert!(pulls[0].summary.is_some());
        }
        other => panic!("unexpected ListThreadPullRequests response: {other:?}"),
    }

    daemon.stop().await;
}

/// A re-run that names its commit runs only that commit's checks; one that names
/// none, as an older app sends it, runs the newest commit's.
#[tokio::test]
async fn a_rerun_names_its_commit_all_the_way_to_the_forge() {
    use serde_json::json;
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let head = "9f2c1d0e8a7b6c5d4e3f2a1b0c9d8e7f6a5b4c3d";
    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "number": 7,
            "title": "Fix the widget",
            "state": "open",
            "user": {"login": "alice"},
            "head": {"ref": "fix", "sha": head},
            "base": {"ref": "main", "sha": "0a1b2c3d4e5f60718293a4b5c6d7e8f901a2b3c4"},
            "updated_at": "2026-01-01T00:00:01Z",
            "created_at": "2026-01-01T00:00:00Z",
        })))
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path(format!(
            "/api/v3/repos/acme/widget/commits/{head}/check-runs"
        )))
        .respond_with(ResponseTemplate::new(200).set_body_json(json!({
            "total_count": 1,
            "check_runs": [{"id": 1, "name": "test", "status": "completed",
                            "conclusion": "failure", "check_suite": {"id": 12}}],
        })))
        .mount(&server)
        .await;
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/check-suites/12/rerequest"))
        .respond_with(ResponseTemplate::new(201))
        .mount(&server)
        .await;

    let (daemon, _data_dir) = boot_with_forge_account(&server.uri()).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let rerun = |expected_head: Option<&str>| ClientRequest::ForgeRerunChecks {
        account_id: None,
        repo: rein_protocol::ForgeRepoRef {
            forge: rein_protocol::ForgeKind::GitHub,
            base_url: server.uri(),
            owner: "acme".into(),
            repo: "widget".into(),
        },
        number: 7,
        expected_head: expected_head.map(Into::into),
    };
    async fn posts(server: &MockServer) -> usize {
        let requests = server.received_requests().await.expect("requests");
        requests
            .iter()
            .filter(|request| request.method.as_str() == "POST")
            .count()
    }

    let gone = "0".repeat(40);
    let refused = client
        .request(rerun(Some(gone.as_str())))
        .await
        .expect_err("another commit is the newest");
    assert_eq!(refused.code, ProtoErrorCode::Conflict, "{refused:?}");
    assert_eq!(
        posts(&server).await,
        0,
        "nothing runs for a commit that is gone"
    );

    for (sent, expected) in [Some(head), None].into_iter().enumerate() {
        let answer = client.request(rerun(expected)).await.expect("re-run");
        assert!(
            matches!(&answer, ResponseBody::ForgeChecks { checks } if checks.head_sha == head),
            "{answer:?}"
        );
        assert_eq!(posts(&server).await, sent + 1, "{expected:?}");
    }

    daemon.stop().await;
}

/// A forge that opens the pull request but not as the draft asked for: the
/// answer, the thread's link and the audit file all say what really exists.
#[tokio::test]
async fn a_draft_the_forge_did_not_make_is_linked_and_audited_as_open() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    let pr = serde_json::json!({
        "number": 7,
        "title": "Add PR watch",
        "state": "open",
        "draft": false,
        "user": {"login": "alice"},
        "head": {"ref": "main", "sha": "sha-1", "repo": {"full_name": "acme/widget"}},
        "base": {"ref": "main", "sha": "base"},
        "updated_at": "2026-01-01T00:00:01Z",
        "html_url": "https://github.com/acme/widget/pull/7",
        "body": "",
        "created_at": "2026-01-01T00:00:00Z"
    });
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .respond_with(ResponseTemplate::new(201).set_body_json(pr.clone()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/7"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr))
        .mount(&server)
        .await;

    let (daemon, data_dir) = boot_with_forge_account(&server.uri()).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let host = host_id_for(&daemon).await;
    let (workspace, _remote) = forge_workspace();
    let created = client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: workspace.path().display().to_string(),
            model: "fake-model".into(),
            prompt: "first".into(),
            attachments: Vec::new(),
            runtime_mode: rein_protocol::RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread");
    let summary = match created {
        ResponseBody::ThreadCreated { summary, .. } => summary,
        other => panic!("unexpected CreateThread response: {other:?}"),
    };

    let opened = client
        .request(ClientRequest::ForgeOpenPr {
            long_push: false,
            thread_id: summary.thread_id.clone(),
            repo: Some(rein_protocol::ForgeRepoRef {
                forge: rein_protocol::ForgeKind::GitHub,
                base_url: server.uri(),
                owner: "acme".into(),
                repo: "widget".into(),
            }),
            title: "Add PR watch".into(),
            body: String::new(),
            base: "main".into(),
            draft: true,
            expect: None,
        })
        .await
        .expect("the pull request exists, so the open is no failure");
    match opened {
        ResponseBody::ForgePrOpened { pr } => {
            assert_eq!(pr.summary.number, 7);
            assert_eq!(pr.summary.state, rein_protocol::ForgePrState::Open);
            assert!(!pr.summary.draft);
        }
        other => panic!("unexpected ForgeOpenPr response: {other:?}"),
    }

    let listed = client
        .request(ClientRequest::ListThreadPullRequests {
            thread_id: summary.thread_id.clone(),
        })
        .await
        .expect("list the thread's pull requests");
    match listed {
        ResponseBody::ThreadPullRequests { pulls, .. } => {
            assert_eq!(pulls.len(), 1, "it is linked all the same: {pulls:?}");
            assert_eq!(pulls[0].number, 7);
        }
        other => panic!("unexpected ListThreadPullRequests response: {other:?}"),
    }

    let trail = std::fs::read_to_string(data_dir.path().join(rein_daemon::forge::AUDIT_FILE))
        .expect("audit trail");
    let opened = trail
        .lines()
        .map(|line| serde_json::from_str::<serde_json::Value>(line).expect("audit line"))
        .filter(|entry| entry["action"] == "pr.opened")
        .collect::<Vec<_>>();
    assert_eq!(opened.len(), 1, "{trail}");
    assert_eq!(opened[0]["metadata"]["draft"], false);
    assert_eq!(opened[0]["metadata"]["draft_requested"], true);

    daemon.stop().await;
}

/// `git_status` and `git_commit` over a real connection, with a slow hook
/// proving the socket keeps answering other requests while git works.
#[cfg(unix)]
#[tokio::test]
async fn git_actions_answer_on_the_wire_and_never_block_the_socket() {
    use std::os::unix::fs::PermissionsExt;

    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let repo = git_repo();
    std::fs::write(repo.path().join("a.txt"), "changed\n").expect("write");
    git_in(repo.path(), &["add", "a.txt"]);

    // The hook parks the commit long enough for another frame to be answered.
    let hooks = repo.path().join(".git/hooks");
    std::fs::create_dir_all(&hooks).expect("hooks dir");
    let hook = hooks.join("pre-commit");
    std::fs::write(&hook, "#!/bin/sh\nsleep 5\n").expect("hook");
    std::fs::set_permissions(&hook, std::fs::Permissions::from_mode(0o755)).expect("chmod");

    let summary = create_in_workspace(
        &mut client,
        host,
        repo.path().to_str().unwrap(),
        "Commit the change",
        HarnessKind::ClaudeCode,
        "fake-model",
    )
    .await;
    client.wait_for_turn_completed().await;

    let status = client
        .request(ClientRequest::GitStatus {
            updates: false,
            thread_id: summary.thread_id.clone(),
        })
        .await
        .expect("git status");
    match status {
        ResponseBody::GitStatus { status } => {
            assert_eq!(status.branch.as_deref(), Some("main"));
            assert_eq!(status.staged.count, 1);
            assert_eq!(status.staged.paths, vec!["a.txt".to_owned()]);
            assert_eq!(status.operation, None);
        }
        other => panic!("unexpected git status response: {other:?}"),
    }

    let commit_id = client
        .send(ClientRequest::GitCommit {
            thread_id: summary.thread_id.clone(),
            message: "Change a".into(),
            include_unstaged: false,
            paths: None,
            whole: None,
            expect: None,
        })
        .await;
    let hosts_id = client.send(ClientRequest::ListHosts).await;

    // The first reply must be the later request: the commit is still in its
    // hook, and the connection kept serving frames meanwhile.
    let first_reply = loop {
        if let ServerFrame::Response { id, .. } = client.read_frame().await {
            break id;
        }
    };
    assert_eq!(
        first_reply, hosts_id,
        "the socket must answer another request while the git action runs"
    );

    let committed = client.response(commit_id).await.expect("git commit");
    match committed {
        ResponseBody::GitCommitted { result } => {
            assert_eq!(result.subject, "Change a");
            assert_eq!(result.status.staged.count, 0);
        }
        other => panic!("unexpected git commit response: {other:?}"),
    }

    daemon.stop().await;
}

/// Worktree requests (list, clear, settings save) and a git status stuck in
/// git answer from their own task: the thread list on the same socket never
/// waits for them (ADR-099). Before, a wedged
/// git held the receive loop for the listing's whole git budget, the app's
/// thread list timed out, and it said it could not reach the daemon.
#[cfg(unix)]
#[tokio::test]
async fn a_wedged_worktree_listing_never_holds_the_thread_list() {
    use std::os::unix::fs::OpenOptionsExt;

    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let repo = git_repo();
    let summary = create_in_workspace(
        &mut client,
        host.clone(),
        repo.path().to_str().unwrap(),
        "Look around",
        HarnessKind::ClaudeCode,
        "fake-model",
    )
    .await;
    client.wait_for_turn_completed().await;
    // A registered project, so saving the worktree settings runs git in it.
    client
        .request(ClientRequest::AddProject {
            host,
            source: rein_protocol::ProjectSource::Existing {
                path: repo.path().to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the project");
    let elsewhere = tempfile::tempdir().expect("a worktree location");

    // `HEAD` becomes a FIFO: every git that looks at this repository now
    // waits in `open` for a writer, like a git that never starts.
    let head = repo.path().join(".git/HEAD");
    let saved = std::fs::read(&head).expect("read HEAD");
    std::fs::remove_file(&head).expect("remove HEAD");
    let made = std::process::Command::new("mkfifo")
        .arg(&head)
        .status()
        .expect("run mkfifo");
    assert!(made.success(), "mkfifo failed");

    let listing = client.send(ClientRequest::ListWorktrees).await;
    let status = client
        .send(ClientRequest::GitStatus {
            updates: false,
            thread_id: summary.thread_id.clone(),
        })
        .await;
    // Settings' Clear all: it lists every entry first, through git.
    let clear = client
        .send(ClientRequest::ClearWorktrees {
            paths: None,
            force: false,
            bulk: true,
            seen: Default::default(),
        })
        .await;
    let save = client
        .send(ClientRequest::SetWorktreeSettings {
            settings: rein_protocol::WorktreeSettings {
                location: Some(elsewhere.path().to_string_lossy().into_owned()),
                ..rein_protocol::WorktreeSettings::default()
            },
        })
        .await;
    let threads = client
        .send(ClientRequest::ListThreads {
            filter: ThreadFilter::default(),
        })
        .await;
    let first_reply = loop {
        if let ServerFrame::Response { id, .. } = client.read_frame().await {
            break id;
        }
    };
    assert_eq!(
        first_reply, threads,
        "the thread list must not wait for worktree or git status requests stuck in git"
    );

    // Unwedge: a regular HEAD for every later git, then release the ones
    // still waiting on the FIFO (opening it to write lets their open finish;
    // they read an empty file and fail).
    let fifo = repo.path().join(".git/HEAD.fifo");
    std::fs::rename(&head, &fifo).expect("move the FIFO aside");
    std::fs::write(&head, &saved).expect("restore HEAD");
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));
    let stop = Arc::clone(&done);
    let release = std::thread::spawn(move || {
        while !stop.load(std::sync::atomic::Ordering::SeqCst) {
            // Succeeds only while a reader waits; closing it at once gives
            // that reader end-of-file.
            let _ = std::fs::OpenOptions::new()
                .write(true)
                .custom_flags(libc::O_NONBLOCK)
                .open(&fifo);
            std::thread::sleep(Duration::from_millis(20));
        }
    });
    let mut answers = client
        .responses(&[listing, status, clear, save])
        .await
        .into_iter();
    let listed = answers.next().unwrap().expect("the listing answers");
    assert!(
        matches!(listed, ResponseBody::Worktrees { .. }),
        "unexpected ListWorktrees response: {listed:?}"
    );
    // The others may report the broken HEAD they read; they only have to
    // answer.
    for _ in 0..3 {
        let _ = answers.next().unwrap();
    }
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    let _ = release.join();
    daemon.stop().await;
}

/// The file tree's badges come from `git status`. A status stuck in git
/// neither holds the socket nor the listing: the thread list answers first,
/// and the folder is listed without badges once its short wait passes
/// (ADR-125). Before, `git status` ran inline on the receive loop with no
/// deadline at all.
#[cfg(unix)]
#[tokio::test]
async fn a_wedged_git_status_never_holds_the_file_tree() {
    use std::os::unix::fs::OpenOptionsExt;

    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let repo = git_repo();
    std::fs::write(repo.path().join("new.txt"), "untracked").expect("write a file");
    create_in_workspace(
        &mut client,
        host.clone(),
        repo.path().to_str().unwrap(),
        "Look around",
        HarnessKind::ClaudeCode,
        "fake-model",
    )
    .await;
    client.wait_for_turn_completed().await;
    let list = || ClientRequest::FsList {
        listing_id: None,
        host: host.clone(),
        workspace: repo.path().to_string_lossy().into_owned(),
        path: String::new(),
    };

    // Healthy: the untracked file has its badge.
    let healthy = client.send(list()).await;
    match client.response(healthy).await.expect("list") {
        ResponseBody::FsListing { listing } => {
            let entry = listing
                .entries
                .iter()
                .find(|entry| entry.name == "new.txt")
                .expect("listed");
            assert_eq!(
                entry.git_status,
                Some(rein_protocol::GitFileStatus::Untracked)
            );
        }
        other => panic!("unexpected FsList response: {other:?}"),
    }

    // `HEAD` becomes a FIFO: every git that looks at this repository now
    // waits in `open` for a writer, like a git that never starts.
    let head = repo.path().join(".git/HEAD");
    let saved = std::fs::read(&head).expect("read HEAD");
    std::fs::remove_file(&head).expect("remove HEAD");
    let made = std::process::Command::new("mkfifo")
        .arg(&head)
        .status()
        .expect("run mkfifo");
    assert!(made.success(), "mkfifo failed");

    let folder = client.send(list()).await;
    let threads = client
        .send(ClientRequest::ListThreads {
            filter: ThreadFilter::default(),
        })
        .await;
    let first_reply = loop {
        if let ServerFrame::Response { id, .. } = client.read_frame().await {
            break id;
        }
    };
    assert_eq!(
        first_reply, threads,
        "the thread list must not wait for git"
    );
    let listed = tokio::time::timeout(Duration::from_secs(15), client.response(folder))
        .await
        .expect("the file tree answers while git is wedged")
        .expect("the file tree lists the folder");
    match listed {
        ResponseBody::FsListing { listing } => {
            assert!(
                listing.entries.iter().any(|entry| entry.name == "new.txt"),
                "the folder is still listed: {listing:?}"
            );
            assert!(
                listing
                    .entries
                    .iter()
                    .all(|entry| entry.git_status.is_none()),
                "no badges from a status that never finished: {listing:?}"
            );
        }
        other => panic!("unexpected FsList response: {other:?}"),
    }

    // Unwedge and release the git still waiting on the FIFO.
    let fifo = repo.path().join(".git/HEAD.fifo");
    std::fs::rename(&head, &fifo).expect("move the FIFO aside");
    std::fs::write(&head, &saved).expect("restore HEAD");
    for _ in 0..50 {
        let _ = std::fs::OpenOptions::new()
            .write(true)
            .custom_flags(libc::O_NONBLOCK)
            .open(&fifo);
        std::thread::sleep(Duration::from_millis(20));
    }
    daemon.stop().await;
}

/// A PR opened the way the Git actions dialog opens one is linked to its
/// thread, so the header badge and the PR page find it afterwards.
#[tokio::test]
async fn a_pull_request_opened_from_the_git_actions_dialog_is_linked_to_its_thread() {
    use wiremock::matchers::{method, path};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path("/api/v3/user"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "login": "alice",
            "name": "Alice Example",
        })))
        .mount(&server)
        .await;
    let pr = serde_json::json!({
        "number": 42,
        "title": "Fix the widget",
        "state": "open",
        "draft": false,
        "user": {"login": "alice"},
        "head": {"ref": "main", "sha": "abc123"},
        "base": {"ref": "main", "sha": "def456"},
        "updated_at": "2024-05-01T12:00:00Z",
        "created_at": "2024-05-01T09:00:00Z",
        "html_url": "https://forge.test/acme/widget/pull/42",
        "body": "Fixes the widget.",
    });
    Mock::given(method("POST"))
        .and(path("/api/v3/repos/acme/widget/pulls"))
        .respond_with(ResponseTemplate::new(201).set_body_json(pr.clone()))
        .expect(1)
        .mount(&server)
        .await;
    Mock::given(method("GET"))
        .and(path("/api/v3/repos/acme/widget/pulls/42"))
        .respond_with(ResponseTemplate::new(200).set_body_json(pr))
        .mount(&server)
        .await;

    // The workspace's remote names a host that maps to the local test forge.
    let data = tempfile::tempdir().expect("data dir");
    std::fs::write(
        data.path().join("forge-hosts.json"),
        serde_json::json!({
            "hosts": [{"host": "forge.test", "forge": "github", "base_url": server.uri()}]
        })
        .to_string(),
    )
    .expect("forge hosts");
    let daemon = boot_in_dir(
        data,
        ThreadManagerOptions {
            settings: LifecycleSettings::default()
                .with_working_exit_grace(chrono::TimeDelta::milliseconds(80))
                .with_stale_bypass(chrono::TimeDelta::seconds(60)),
            tick_interval: Duration::from_millis(20),
            clock: None,
        },
        FakeHarness::new(),
        false,
        None,
        None,
    )
    .await;

    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let repo = git_repo();
    let bare = tempfile::tempdir().expect("bare");
    let output = std::process::Command::new("git")
        .args(["init", "--bare", "-b", "main"])
        .arg(bare.path())
        .env("GIT_TERMINAL_PROMPT", "0")
        .output()
        .expect("init bare");
    assert!(output.status.success());
    git_in(
        repo.path(),
        &[
            "remote",
            "add",
            "origin",
            "https://forge.test/acme/widget.git",
        ],
    );
    let push_url = format!("file://{}", bare.path().to_str().unwrap());
    // The fetch URL names the forge the daemon detects; the push URL is the
    // local bare repository, so a push never leaves the machine.
    git_in(
        repo.path(),
        &["remote", "set-url", "--push", "origin", &push_url],
    );

    let added = client
        .request(ClientRequest::ForgeAddAccount {
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            token: "test-token".into(),
            username: Some("alice".into()),
            source: ForgeCredentialSource::Pat,
            repository: None,
        })
        .await
        .expect("add forge account");
    assert!(
        matches!(added, ResponseBody::ForgeAccount { .. }),
        "{added:?}"
    );

    let summary = create_in_workspace(
        &mut client,
        host,
        repo.path().to_str().unwrap(),
        "Open the pull request",
        HarnessKind::ClaudeCode,
        "fake-model",
    )
    .await;
    client.wait_for_turn_completed().await;

    let opened = client
        .request(ClientRequest::ForgeOpenPr {
            long_push: false,
            thread_id: summary.thread_id.clone(),
            repo: None,
            title: "Fix the widget".into(),
            body: "Fixes the widget.".into(),
            base: "main".into(),
            draft: false,
            expect: None,
        })
        .await
        .expect("open the pull request");
    match opened {
        ResponseBody::ForgePrOpened { pr } => assert_eq!(pr.summary.number, 42),
        other => panic!("unexpected open PR response: {other:?}"),
    }

    let listed = client
        .request(ClientRequest::ListThreadPullRequests {
            thread_id: summary.thread_id.clone(),
        })
        .await
        .expect("list links");
    match listed {
        ResponseBody::ThreadPullRequests { pulls, .. } => {
            assert_eq!(pulls.len(), 1, "the opened PR is linked to its thread");
            assert_eq!(pulls[0].number, 42);
            assert_eq!(pulls[0].repo.owner, "acme");
            assert_eq!(pulls[0].repo.repo, "widget");
            assert_eq!(
                pulls[0]
                    .summary
                    .as_ref()
                    .map(|summary| summary.title.as_str()),
                Some("Fix the widget")
            );
        }
        other => panic!("unexpected thread pull requests response: {other:?}"),
    }

    daemon.stop().await;
}

/// The git button pins the branch and push remote it decided from, and the
/// daemon refuses every write in the chain once the workspace stops matching:
/// a pull request on a repository other than the one the branch pushes to
/// (which would publish the branch twice and move its upstream), and a commit
/// or push after the branch was switched mid-chain. Nothing is written.
#[tokio::test]
async fn a_pinned_git_chain_refuses_every_write_once_the_workspace_moves() {
    use wiremock::matchers::{method, path_regex};
    use wiremock::{Mock, MockServer, ResponseTemplate};

    let server = MockServer::start().await;
    Mock::given(method("GET"))
        .and(path_regex("^/api/v3/user$"))
        .respond_with(ResponseTemplate::new(200).set_body_json(serde_json::json!({
            "login": "alice",
        })))
        .mount(&server)
        .await;
    // No pull request may be asked for.
    Mock::given(method("POST"))
        .and(path_regex("/pulls$"))
        .respond_with(ResponseTemplate::new(500))
        .expect(0)
        .mount(&server)
        .await;

    let data = tempfile::tempdir().expect("data dir");
    std::fs::write(
        data.path().join("forge-hosts.json"),
        serde_json::json!({
            "hosts": [{"host": "forge.test", "forge": "github", "base_url": server.uri()}]
        })
        .to_string(),
    )
    .expect("forge hosts");
    let daemon = boot_in_dir(
        data,
        ThreadManagerOptions {
            settings: LifecycleSettings::default()
                .with_working_exit_grace(chrono::TimeDelta::milliseconds(80))
                .with_stale_bypass(chrono::TimeDelta::seconds(60)),
            tick_interval: Duration::from_millis(20),
            clock: None,
        },
        FakeHarness::new(),
        false,
        None,
        None,
    )
    .await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    // No origin: a mirror sorts first, and the branch tracks the work remote.
    let repo = git_repo();
    let mirror = tempfile::tempdir().expect("mirror");
    let work = tempfile::tempdir().expect("work");
    for bare in [mirror.path(), work.path()] {
        let output = std::process::Command::new("git")
            .args(["init", "--bare", "-b", "main"])
            .arg(bare)
            .output()
            .expect("init bare");
        assert!(output.status.success());
    }
    for (name, slug, bare) in [
        ("a-mirror", "mirror", mirror.path()),
        ("z-work", "widget", work.path()),
    ] {
        git_in(
            repo.path(),
            &[
                "remote",
                "add",
                name,
                &format!("https://forge.test/acme/{slug}.git"),
            ],
        );
        // Pushes travel to a local bare repository; the configured URL
        // still names the forge repository.
        git_in(
            repo.path(),
            &[
                "config",
                &format!("url.file://{}.pushInsteadOf", bare.to_str().unwrap()),
                &format!("https://forge.test/acme/{slug}.git"),
            ],
        );
    }
    git_in(repo.path(), &["switch", "-c", "feature"]);
    std::fs::write(repo.path().join("a.txt"), "feature\n").expect("write");
    git_in(repo.path(), &["commit", "-am", "Feature work"]);
    git_in(repo.path(), &["push", "-u", "z-work", "feature"]);
    git_in(
        repo.path(),
        &["config", "branch.feature.merge", "refs/heads/feature"],
    );

    let added = client
        .request(ClientRequest::ForgeAddAccount {
            forge: ForgeKind::GitHub,
            base_url: server.uri(),
            token: "test-token".into(),
            username: Some("alice".into()),
            source: ForgeCredentialSource::Pat,
            repository: None,
        })
        .await
        .expect("add forge account");
    assert!(
        matches!(added, ResponseBody::ForgeAccount { .. }),
        "{added:?}"
    );

    let summary = create_in_workspace(
        &mut client,
        host,
        repo.path().to_str().unwrap(),
        "Pinned chain",
        HarnessKind::ClaudeCode,
        "fake-model",
    )
    .await;
    client.wait_for_turn_completed().await;

    // What the button decides from.
    let status = match client
        .request(ClientRequest::GitStatus {
            updates: false,
            thread_id: summary.thread_id.clone(),
        })
        .await
        .expect("status")
    {
        ResponseBody::GitStatus { status } => status,
        other => panic!("unexpected status response: {other:?}"),
    };
    assert_eq!(status.remote_count, Some(2));
    let target = status.push_target.expect("a push target");
    assert_eq!(target.remote, "z-work");
    assert_eq!(
        target.repo.as_ref().map(|repo| repo.repo.as_str()),
        Some("widget"),
        "the repository the push goes to"
    );
    let pinned = rein_protocol::GitTarget {
        head_commit: None,
        branch: "feature".into(),
        push_remote: Some(target.remote.clone()),
        push_url: Some(target.url.clone()),
        fetch_url: target.fetch_url.clone(),
        base_repo: None,
    };

    // A pull request on the mirror's repository is refused before any push.
    let mirror_repo = rein_protocol::ForgeRepoRef {
        forge: ForgeKind::GitHub,
        base_url: server.uri(),
        owner: "acme".into(),
        repo: "mirror".into(),
    };
    let refused = client
        .request(ClientRequest::ForgeOpenPr {
            long_push: false,
            thread_id: summary.thread_id.clone(),
            repo: Some(mirror_repo),
            title: "Feature".into(),
            body: String::new(),
            base: "main".into(),
            draft: false,
            expect: Some(pinned.clone()),
        })
        .await
        .expect_err("the mirror is not where the branch pushes");
    assert!(
        refused
            .message
            .contains("acme/mirror is not where feature pushes"),
        "{}",
        refused.message
    );
    let mirror_feature = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(mirror.path())
        .args(["rev-parse", "--verify", "--quiet", "refs/heads/feature"])
        .output()
        .expect("rev-parse");
    assert!(
        !mirror_feature.status.success(),
        "nothing was pushed to the mirror"
    );
    assert_eq!(
        git_in(
            repo.path(),
            &["rev-parse", "--abbrev-ref", "feature@{upstream}"]
        ),
        "z-work/feature",
        "the upstream did not move"
    );

    // The branch is switched while the commit message is being written.
    git_in(repo.path(), &["switch", "main"]);
    std::fs::write(repo.path().join("b.txt"), "dirty on main\n").expect("write");
    let main_before = git_in(repo.path(), &["rev-parse", "main"]);
    let commit = client
        .request(ClientRequest::GitCommit {
            thread_id: summary.thread_id.clone(),
            message: "Feature work, part two".into(),
            include_unstaged: true,
            paths: None,
            whole: None,
            expect: Some(pinned.clone()),
        })
        .await
        .expect_err("main is not the pinned branch");
    assert!(commit.message.contains("now on main"), "{}", commit.message);
    assert_eq!(git_in(repo.path(), &["rev-parse", "main"]), main_before);
    assert_eq!(
        git_in(repo.path(), &["status", "--porcelain"]),
        "M b.txt",
        "nothing was staged"
    );
    let push = client
        .request(ClientRequest::GitPush {
            long_push: false,
            thread_id: summary.thread_id.clone(),
            set_upstream: true,
            expect: Some(pinned),
        })
        .await
        .expect_err("main is not the pinned branch");
    assert!(
        push.message.contains("nothing was pushed"),
        "{}",
        push.message
    );
    let work_main = std::process::Command::new("git")
        .arg("--git-dir")
        .arg(work.path())
        .args(["rev-parse", "--verify", "--quiet", "refs/heads/main"])
        .output()
        .expect("rev-parse");
    assert!(!work_main.status.success(), "main was not pushed");

    daemon.stop().await;
}

/// The git button asks for text with a fallback. With no model able to write
/// it (here: generation Off) the daemon answers with plain words from the
/// change and says so; without the fallback it still answers empty; and a
/// model that was asked and refused is reported, never papered over.
#[tokio::test]
async fn git_text_falls_back_to_plain_words_only_when_no_model_can_write() {
    use rein_protocol::{
        SourceControlModelMode, SourceControlModelSetting, TextGenerationSettings,
        TextGeneratorDraft, TextGeneratorKind, TitleModelSetting,
    };
    use wiremock::matchers::method;
    use wiremock::{Mock, ResponseTemplate};

    // A text generator whose provider refuses its key.
    let server = wiremock::MockServer::start().await;
    Mock::given(method("POST"))
        .respond_with(ResponseTemplate::new(401).set_body_json(serde_json::json!({
            "error": { "message": "bad key" }
        })))
        .mount(&server)
        .await;
    let support = tempfile::tempdir().expect("support dir");
    let service = Arc::new(
        rein_daemon::text_generation::TextGenerationService::open(support.path())
            .expect("open text generation")
            .with_file_keys()
            .expect("file keys"),
    );
    let generator = service
        .add_generator(TextGeneratorDraft {
            name: "Refuses its key".into(),
            kind: TextGeneratorKind::OpenAiCompatible,
            base_url: format!("{}/v1", server.uri()),
            model: "tiny-model".into(),
            api_key: None,
        })
        .await
        .expect("add generator");
    service
        .set_settings(TextGenerationSettings {
            title: TitleModelSetting::off(),
            source_control: SourceControlModelSetting::off(),
        })
        .await
        .expect("messages off");
    let daemon = boot_inner_with_text_generation(
        ThreadManagerOptions::default(),
        FakeHarness::new(),
        true,
        Some(Arc::clone(&service)),
    )
    .await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    // A branch with two commits ahead of main and one uncommitted change.
    let repo = git_repo();
    git_in(repo.path(), &["switch", "-c", "feature"]);
    std::fs::write(repo.path().join("a.txt"), "first\n").expect("write");
    git_in(repo.path(), &["commit", "-am", "First change"]);
    std::fs::write(repo.path().join("a.txt"), "second\n").expect("write");
    git_in(repo.path(), &["commit", "-am", "Second change"]);
    std::fs::write(repo.path().join("b.txt"), "dirty\n").expect("write");

    let summary = create_in_workspace(
        &mut client,
        host,
        repo.path().to_str().unwrap(),
        "Grow the widget",
        HarnessKind::ClaudeCode,
        "fake-model",
    )
    .await;
    client.wait_for_turn_completed().await;

    let commit_text = |fallback: bool, expect| ClientRequest::GenerateGitCommitMessage {
        thread_id: summary.thread_id.clone(),
        include_unstaged: true,
        paths: None,
        whole: None,
        fallback,
        expect,
    };
    let pr_text = |expect| ClientRequest::GeneratePullRequestText {
        thread_id: summary.thread_id.clone(),
        base: Some("main".into()),
        base_remote: None,
        fallback: true,
        expect,
    };
    match client
        .request(commit_text(true, None))
        .await
        .expect("fallback")
    {
        ResponseBody::GeneratedCommitMessage { message, fallback } => {
            assert_eq!(message, "Update b.txt");
            assert!(fallback, "the reply says the words are plain");
        }
        other => panic!("unexpected response: {other:?}"),
    }
    match client.request(commit_text(false, None)).await.expect("off") {
        ResponseBody::GeneratedCommitMessage { message, fallback } => {
            assert_eq!(message, "", "the panel's Generate still leaves it empty");
            assert!(!fallback);
        }
        other => panic!("unexpected response: {other:?}"),
    }

    match client.request(pr_text(None)).await.expect("fallback") {
        ResponseBody::GeneratedPullRequestText {
            title,
            body,
            fallback,
        } => {
            assert!(fallback);
            assert_eq!(
                title, "Grow the widget",
                "several commits take the thread title"
            );
            assert!(
                body.starts_with("## Commits\n\n- First change\n- Second change"),
                "{body}"
            );
        }
        other => panic!("unexpected response: {other:?}"),
    }

    // A model that is asked and refuses is an error, fallback or not.
    service
        .set_settings(TextGenerationSettings {
            title: TitleModelSetting::off(),
            source_control: SourceControlModelSetting {
                mode: SourceControlModelMode::TextGenerator,
                generator_id: Some(generator.id.clone()),
                ..SourceControlModelSetting::off()
            },
        })
        .await
        .expect("use the generator");
    // Even a branch at the same commit can have another working diff.
    let pin = rein_protocol::GitTarget {
        branch: "feature".into(),
        head_commit: Some(git_in(repo.path(), &["rev-parse", "HEAD"])),
        push_remote: None,
        push_url: None,
        fetch_url: None,
        base_repo: None,
    };
    let before = server.received_requests().await.unwrap().len();
    git_in(repo.path(), &["switch", "-c", "private"]);
    for request in [commit_text(true, Some(pin.clone())), pr_text(Some(pin))] {
        let error = client.request(request).await.unwrap_err();
        assert_eq!(error.code, rein_protocol::ProtoErrorCode::Conflict);
    }
    git_in(repo.path(), &["switch", "feature"]);
    // A selected file with unstaged edits the panel never warned about
    // must not reach the provider, even on the expected branch.
    let error = client
        .request(ClientRequest::GenerateGitCommitMessage {
            thread_id: summary.thread_id.clone(),
            include_unstaged: false,
            paths: Some(vec!["b.txt".into()]),
            whole: Some(vec![]),
            fallback: false,
            expect: None,
        })
        .await
        .expect_err("unseen unstaged edits");
    assert_eq!(error.code, rein_protocol::ProtoErrorCode::Conflict);
    assert_eq!(server.received_requests().await.unwrap().len(), before);
    let refused = client
        .request(commit_text(true, None))
        .await
        .expect_err("the provider refused its key");
    assert!(
        refused.message.contains("rejected its key"),
        "{}",
        refused.message
    );
    let refused = client
        .request(pr_text(None))
        .await
        .expect_err("the provider refused its key");
    assert!(
        refused.message.contains("rejected its key"),
        "{}",
        refused.message
    );

    daemon.stop().await;
}

async fn account_limits(client: &mut Client, refresh: bool) -> rein_protocol::AccountLimitsReport {
    match client
        .request(ClientRequest::GetAccountLimits { refresh })
        .await
        .expect("account limits")
    {
        ResponseBody::AccountLimits { report } => report,
        other => panic!("unexpected GetAccountLimits response: {other:?}"),
    }
}

#[tokio::test]
async fn account_limits_follow_routing_between_the_local_cli_and_a_proxy_profile() {
    use rein_protocol::{
        AccountLimit, AccountLimitSourceKind, AccountLimitSourceState, LimitWindow, LimitWindowKind,
    };

    let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
    let limits = harness.account_limits();
    limits.set(AccountLimit {
        id: "codex".into(),
        provider: "codex".into(),
        plan: Some("Plus".into()),
        windows: vec![LimitWindow {
            id: "five_hour".into(),
            kind: LimitWindowKind::Session,
            used_percent: Some(20.0),
            ..LimitWindow::default()
        }],
        ..AccountLimit::default()
    });
    let daemon = boot_inner(ThreadManagerOptions::default(), harness, true).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let report = account_limits(&mut client, false).await;
    assert_eq!(report.sources.len(), 1, "{report:?}");
    let local = &report.sources[0];
    assert_eq!(local.kind, AccountLimitSourceKind::Local);
    assert_eq!(local.harnesses, [HarnessKind::Codex]);
    assert_eq!(local.accounts[0].harness, Some(HarnessKind::Codex));
    assert_eq!(local.accounts[0].plan.as_deref(), Some("Plus"));

    // Served from the cache; a refresh this soon is held to the throttle.
    account_limits(&mut client, false).await;
    account_limits(&mut client, true).await;
    assert_eq!(limits.reads(), 1);

    let profile = match client
        .request(ClientRequest::AddProxyProfile {
            profile: ProxyProfileDraft {
                name: "home".into(),
                // Never dialled: without a management key nothing is read.
                base_url: "http://127.0.0.1:9".into(),
                management_key: None,
                api_key: None,
                access_keys: Vec::new(),
                default: true,
            },
        })
        .await
        .expect("add proxy profile")
    {
        ResponseBody::ProxyProfile { profile } => profile,
        other => panic!("unexpected AddProxyProfile response: {other:?}"),
    };
    let report = account_limits(&mut client, false).await;
    assert_eq!(report.sources.len(), 2);
    assert_eq!(report.sources[0].kind, AccountLimitSourceKind::Local);
    assert_eq!(report.sources[1].label, "home");
    assert!(
        report.sources[1].harnesses.is_empty(),
        "no harness routes here yet"
    );
    assert_eq!(
        report.sources[1].state,
        AccountLimitSourceState::ManagementKeyMissing
    );

    client
        .request(ClientRequest::SetProxyHarnessOverride {
            profile_id: profile.id.clone(),
            harness: HarnessKind::Codex,
            enabled: true,
            access_key: None,
        })
        .await
        .expect("route Codex through the profile");
    let report = account_limits(&mut client, false).await;
    assert_eq!(report.sources.len(), 1, "no local harness is left to read");
    assert_eq!(report.sources[0].id, profile.id.as_str());
    assert_eq!(report.sources[0].harnesses, [HarnessKind::Codex]);
    assert_eq!(limits.reads(), 1, "the routed CLI is not probed");
}

#[tokio::test]
async fn a_slow_account_limits_read_does_not_hold_up_other_requests_on_its_connection() {
    use rein_protocol::AccountLimit;

    let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
    let limits = harness.account_limits();
    limits.set(AccountLimit {
        id: "codex".into(),
        provider: "codex".into(),
        ..AccountLimit::default()
    });
    // The CLI does not answer until the test says so.
    let gate = limits.hold();
    let daemon = boot_inner(ThreadManagerOptions::default(), harness, true).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    let slow = client
        .send(ClientRequest::GetAccountLimits { refresh: false })
        .await;
    while limits.reads() == 0 {
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    // The same socket keeps answering while the read is held open.
    let settings = tokio::time::timeout(
        Duration::from_secs(5),
        client.request(ClientRequest::GetAccountLimitsSettings),
    )
    .await
    .expect("a second request is answered while the read is held")
    .expect("settings");
    assert!(matches!(
        settings,
        ResponseBody::AccountLimitsSettings { .. }
    ));
    gate.release();
    match client.response(slow).await.expect("account limits") {
        ResponseBody::AccountLimits { report } => {
            assert_eq!(report.sources[0].accounts[0].id, "codex");
        }
        other => panic!("unexpected GetAccountLimits response: {other:?}"),
    }
}

#[tokio::test]
async fn account_limits_push_a_frame_on_refresh_and_keep_their_interval() {
    use rein_protocol::{
        AccountLimit, AccountLimitsInterval, AccountLimitsRemoteState, AccountLimitsSettings,
    };

    let harness = FakeHarness::new().with_kind(HarnessKind::Codex);
    harness.account_limits().set(AccountLimit {
        id: "codex".into(),
        provider: "codex".into(),
        ..AccountLimit::default()
    });
    let daemon = boot_inner(ThreadManagerOptions::default(), harness, true).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    // Not signed in to connect: this machine only, and the report says so.
    let report = account_limits(&mut client, false).await;
    assert_eq!(
        report.remote_state,
        Some(AccountLimitsRemoteState::SignedOut)
    );
    assert!(report.sources[0].accounts[0].machines[0].local);

    // A refresh answers and also reaches every subscriber as a frame.
    let id = client
        .send(ClientRequest::GetAccountLimits { refresh: true })
        .await;
    let (mut answered, mut pushed) = (None, None);
    while answered.is_none() || pushed.is_none() {
        match client.read_frame().await {
            ServerFrame::Response { id: got, result } if got == id => {
                answered = Some(result.expect("account limits"));
            }
            ServerFrame::AccountLimitsChanged { report } => pushed = Some(report),
            _ => {}
        }
    }
    match answered {
        Some(ResponseBody::AccountLimits { report }) => {
            assert_eq!(Some(report), pushed, "the frame carries the same report");
        }
        other => panic!("unexpected GetAccountLimits response: {other:?}"),
    }

    let settings = |response| match response {
        ResponseBody::AccountLimitsSettings { settings, editable } => {
            assert!(editable, "a loopback connection may change the interval");
            settings
        }
        other => panic!("unexpected account-limit settings response: {other:?}"),
    };
    let current = settings(
        client
            .request(ClientRequest::GetAccountLimitsSettings)
            .await
            .expect("get settings"),
    );
    assert_eq!(current.refresh_interval, AccountLimitsInterval::FiveMinutes);
    let saved = settings(
        client
            .request(ClientRequest::SetAccountLimitsSettings {
                settings: AccountLimitsSettings {
                    refresh_interval: AccountLimitsInterval::FifteenMinutes,
                },
            })
            .await
            .expect("set settings"),
    );
    assert_eq!(
        saved.refresh_interval,
        AccountLimitsInterval::FifteenMinutes
    );
    let reread = settings(
        client
            .request(ClientRequest::GetAccountLimitsSettings)
            .await
            .expect("get settings"),
    );
    assert_eq!(reread, saved);
}

#[tokio::test]
async fn custom_model_prices_are_saved_cleared_and_checked() {
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let prices = |response| match response {
        ResponseBody::UsagePrices { prices, .. } => prices,
        other => panic!("unexpected usage prices response: {other:?}"),
    };

    let empty = prices(
        client
            .request(ClientRequest::GetUsagePrices)
            .await
            .expect("get prices"),
    );
    assert!(empty.overrides.is_empty());
    assert!(empty.editable, "a loopback connection may change prices");

    let price = rein_protocol::ModelPriceOverride {
        input_per_million: 3_000_000,
        output_per_million: 15_000_000,
        cache_read_per_million: Some(300_000),
        cache_write_per_million: None,
    };
    let mut changes = std::collections::BTreeMap::new();
    changes.insert("team/model-x".to_owned(), Some(price));
    let saved = prices(
        client
            .request(ClientRequest::SetUsagePrices { changes })
            .await
            .expect("set prices"),
    );
    assert_eq!(saved.overrides.get("team/model-x"), Some(&price));
    assert!(
        saved
            .models
            .iter()
            .any(|model| model.model == "team/model-x"),
        "a priced model is offered even before it runs"
    );

    let mut blank = std::collections::BTreeMap::new();
    blank.insert("   ".to_owned(), Some(price));
    let refused = client
        .request(ClientRequest::SetUsagePrices { changes: blank })
        .await
        .expect_err("a blank model id is refused");
    assert_eq!(refused.code, rein_protocol::ProtoErrorCode::InvalidRequest);

    let mut clear = std::collections::BTreeMap::new();
    clear.insert("team/model-x".to_owned(), None);
    let cleared = prices(
        client
            .request(ClientRequest::SetUsagePrices { changes: clear })
            .await
            .expect("clear prices"),
    );
    assert!(cleared.overrides.is_empty());

    let hide_answer = |response| match response {
        ResponseBody::UsagePrices {
            prices,
            changed,
            mark,
        } => (prices, changed, mark),
        other => panic!("unexpected hide response: {other:?}"),
    };
    let hide_x = || ClientRequest::SetHiddenUsageModels {
        changes: std::collections::BTreeMap::from([("team/model-x".to_owned(), true)]),
        hidden_by: None,
        seen_rows: None,
    };
    let (hidden, _, first_mark) =
        hide_answer(client.request(hide_x()).await.expect("hide a model"));
    assert!(hidden.hidden.contains("team/model-x"));
    let first_mark = first_mark.expect("a hide answers with its mark");
    // Hiding it again changes nothing, and the answer says so; it is now the
    // hide an Undo must name.
    let (_, changed, second_mark) =
        hide_answer(client.request(hide_x()).await.expect("hide again"));
    assert_eq!(changed, Some(Vec::new()), "nothing new was hidden");
    let reread = prices(
        client
            .request(ClientRequest::GetUsagePrices)
            .await
            .expect("get prices"),
    );
    assert!(reread.hidden.contains("team/model-x"), "hiding is saved");
    let undo = |mark: String| ClientRequest::SetHiddenUsageModels {
        changes: std::collections::BTreeMap::from([("team/model-x".to_owned(), false)]),
        hidden_by: Some(mark),
        seen_rows: None,
    };
    let stale = client
        .request(undo(first_mark))
        .await
        .expect_err("the first hide's Undo is stale");
    assert_eq!(stale.code, rein_protocol::ProtoErrorCode::Conflict);
    let (shown, _, _) = hide_answer(
        client
            .request(undo(second_mark.expect("mark")))
            .await
            .expect("the last hide's Undo shows it"),
    );
    assert!(shown.hidden.is_empty());

    // Merging: two models into one named row, saved and read back, then a
    // refused chain and an unmerge that dissolves the row.
    let merges = |response| match response {
        ResponseBody::UsageModelMerges { prices, changed } => (prices, changed),
        other => panic!("unexpected merge response: {other:?}"),
    };
    let mut merge = std::collections::BTreeMap::new();
    merge.insert("team/model-x".to_owned(), Some("Model X".to_owned()));
    merge.insert("proxy/model-x".to_owned(), Some("Model X".to_owned()));
    let (merged, changed) = merges(
        client
            .request(ClientRequest::SetUsageModelMerges {
                changes: merge,
                seen_rows: None,
            })
            .await
            .expect("merge models"),
    );
    assert_eq!(changed.len(), 2, "the answer says what changed");
    assert_eq!(
        changed
            .get("proxy/model-x")
            .and_then(|change| change.after.as_deref()),
        Some("Model X")
    );
    assert_eq!(
        merged.merged.get("proxy/model-x").map(String::as_str),
        Some("Model X")
    );
    assert_eq!(merged.merged.len(), 2);
    assert!(
        merged
            .models
            .iter()
            .any(|model| model.model == "proxy/model-x"),
        "a merged model is listed so it can be taken out again"
    );
    let reread = prices(
        client
            .request(ClientRequest::GetUsagePrices)
            .await
            .expect("get prices"),
    );
    assert_eq!(reread.merged, merged.merged, "merges are saved");
    let mut chain = std::collections::BTreeMap::new();
    chain.insert("other".to_owned(), Some("team/model-x".to_owned()));
    chain.insert("another".to_owned(), Some("team/model-x".to_owned()));
    let refused = client
        .request(ClientRequest::SetUsageModelMerges {
            changes: chain,
            seen_rows: None,
        })
        .await
        .expect_err("a row named after another row's member is refused");
    assert_eq!(refused.code, ProtoErrorCode::InvalidRequest);
    let mut unmerge = std::collections::BTreeMap::new();
    unmerge.insert("proxy/model-x".to_owned(), None);
    // A change built from a row that holds other members now saves nothing.
    let mut stale = std::collections::BTreeMap::new();
    stale.insert("Model X".to_owned(), vec!["proxy/model-x".to_owned()]);
    let conditional = client
        .request(ClientRequest::SetUsageModelMerges {
            changes: unmerge.clone(),
            seen_rows: Some(stale),
        })
        .await
        .expect_err("a stale row is refused");
    assert_eq!(conditional.code, ProtoErrorCode::Conflict);
    let (unmerged, _) = merges(
        client
            .request(ClientRequest::SetUsageModelMerges {
                changes: unmerge,
                seen_rows: None,
            })
            .await
            .expect("unmerge"),
    );
    assert!(unmerged.merged.is_empty(), "a row of one is dissolved");
}

/// The desktop app keeps the sidecar's stdin open while it waits for a
/// graceful exit after SIGTERM (ADR-095). The control channel's reader must not
/// hold the process: a real `reind serve` with an open stdin pipe exits.
#[cfg(unix)]
#[test]
fn a_sidecar_with_its_control_channel_open_still_exits_on_sigterm() {
    use std::io::{BufRead, BufReader, Write};
    use std::process::{Command, Stdio};

    let dir = tempfile::tempdir().expect("tempdir");
    let home = dir.path().join("home");
    std::fs::create_dir_all(&home).expect("home");
    let mut child = Command::new(env!("CARGO_BIN_EXE_reind"))
        .args(["--data-dir"])
        .arg(dir.path().join("data"))
        .args(["--bind", "127.0.0.1:0", "--tailscale", "off", "serve"])
        .env("HOME", &home)
        .env("XDG_CONFIG_HOME", home.join(".config"))
        .env("XDG_DATA_HOME", home.join(".local/share"))
        .env("REIN_DESKTOP_CONTROL", "stdio")
        .env("REIN_LOG", "rein_daemon=info")
        .env_remove("REIN_DATA_DIR")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .spawn()
        .expect("spawn reind");
    // The app's hello, and the pipe stays open from here on.
    let mut stdin = child.stdin.take().expect("stdin");
    stdin
        .write_all(b"{\"type\":\"hello\",\"version\":1,\"enabled\":false}\n")
        .expect("hello");
    stdin.flush().expect("flush");

    let stdout = child.stdout.take().expect("stdout");
    let (ready_tx, ready_rx) = std::sync::mpsc::channel();
    std::thread::spawn(move || {
        let mut ready = Some(ready_tx);
        for line in BufReader::new(stdout).lines() {
            let Ok(line) = line else { break };
            if line.contains("reind ready")
                && let Some(ready) = ready.take()
            {
                let _ = ready.send(());
            }
        }
    });
    if ready_rx.recv_timeout(Duration::from_secs(60)).is_err() {
        let _ = child.kill();
        panic!("reind did not start");
    }
    // "ready" is logged after the SIGTERM listener is installed, so the
    // signal can follow at once.

    // SAFETY: signalling our own child by its pid.
    unsafe { libc::kill(child.id() as libc::pid_t, libc::SIGTERM) };
    let deadline = std::time::Instant::now() + Duration::from_secs(20);
    let status = loop {
        if let Some(status) = child.try_wait().expect("wait") {
            break Some(status);
        }
        if std::time::Instant::now() >= deadline {
            break None;
        }
        std::thread::sleep(Duration::from_millis(50));
    };
    if status.is_none() {
        let _ = child.kill();
        let _ = child.wait();
    }
    drop(stdin);
    let status = status.expect("reind exited after SIGTERM while its stdin stayed open");
    assert!(status.success(), "graceful exit, got {status:?}");
}

/// The user rows of one thread that carry `item_id`.
async fn user_items_named(client: &mut Client, thread_id: &ThreadId, item_id: &str) -> usize {
    let response = client
        .request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: 0,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        })
        .await
        .expect("get thread");
    let ResponseBody::Thread { events, .. } = response else {
        panic!("unexpected get response: {response:?}");
    };
    events
        .iter()
        .filter(|event| {
            matches!(
                &event.event,
                Event::ItemCompleted {
                    item: Item::Message { item_id: id, role: MessageRole::User, .. },
                    ..
                } if id == item_id
            )
        })
        .count()
}

fn send_with_id(thread_id: &ThreadId, text: &str, client_message_id: &str) -> ClientRequest {
    ClientRequest::SendMessage {
        thread_id: thread_id.clone(),
        text: text.into(),
        attachments: Vec::new(),
        steer: false,
        turn_id: None,
        client_message_id: Some(client_message_id.into()),
    }
}

/// A message resent with the same client id (a lost answer, a dropped
/// connection) is appended once and answered with the first answer
/// (ADR-093), on the same connection or another one.
#[tokio::test]
async fn a_resent_message_with_the_same_client_id_is_appended_once() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let mut client = Client::connect(&daemon).await;
    client.hello().await;
    let summary = create_with_host(&mut client, host, "first", HarnessKind::ClaudeCode).await;
    let thread_id = summary.thread_id.clone();
    client.wait_for_turn_completed().await;

    let first = client
        .request(send_with_id(&thread_id, "only once", "cm-once"))
        .await
        .expect("send");
    assert!(
        matches!(first, ResponseBody::MessageAccepted { .. }),
        "{first:?}"
    );
    let again = client
        .request(send_with_id(&thread_id, "only once", "cm-once"))
        .await
        .expect("resend");
    assert_eq!(again, first, "a resend gets the first answer");
    client.wait_for_turn_completed().await;

    // A second connection (the reconnect after a drop) gets the same answer.
    let mut other = Client::connect(&daemon).await;
    other.hello().await;
    let third = other
        .request(send_with_id(&thread_id, "only once", "cm-once"))
        .await
        .expect("resend elsewhere");
    assert_eq!(third, first);
    assert_eq!(
        user_items_named(&mut other, &thread_id, "item_client_cm-once").await,
        1,
        "the message is in the thread exactly once"
    );

    // An id is printable and bounded, like a start id.
    let refused = other
        .request(send_with_id(&thread_id, "bad id", "has space"))
        .await
        .expect_err("a malformed id is refused");
    assert_eq!(refused.code, ProtoErrorCode::InvalidRequest);
    daemon.stop().await;
}

/// The daemon forgets its registry when it restarts; the thread does not. A
/// resend after a restart finds the message by its client id and is never
/// appended again (ADR-093).
#[tokio::test]
async fn a_resent_message_is_not_appended_again_after_a_restart() {
    let data_dir = tempfile::tempdir().expect("data");
    let boot = || {
        boot_at(
            data_dir.path().to_path_buf(),
            None,
            ThreadManagerOptions::default(),
            FakeHarness::new(),
            true,
            None,
            None,
        )
    };
    let first = boot().await;
    let host = host_id_for(&first).await;
    let mut client = Client::connect(&first).await;
    client.hello().await;
    let created = create_with_host(&mut client, host, "first", HarnessKind::ClaudeCode).await;
    let thread_id = created.thread_id.clone();
    client.wait_for_turn_completed().await;
    let accepted = client
        .request(send_with_id(&thread_id, "survives", "cm-restart"))
        .await
        .expect("send");
    assert!(
        matches!(accepted, ResponseBody::MessageAccepted { .. }),
        "{accepted:?}"
    );
    client.wait_for_turn_completed().await;
    drop(client);
    first.stop().await;

    let second = boot().await;
    let mut client = Client::connect(&second).await;
    client.hello().await;
    let again = client
        .request(send_with_id(&thread_id, "survives", "cm-restart"))
        .await
        .expect("resend after restart");
    assert_eq!(
        again, accepted,
        "a resend after a restart gets exactly the first answer"
    );
    assert_eq!(
        user_items_named(&mut client, &thread_id, "item_client_cm-restart").await,
        1,
        "the restart did not let the resend append it again"
    );
    second.stop().await;
}

/// `rein.json` over the wire (ADR-147): a folder the daemon does not serve is
/// refused, a registered project's file is read, approved by the content the
/// client saw, and only then runs.
#[tokio::test]
async fn project_config_is_scoped_to_served_folders_and_runs_only_once_approved() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;
    let repo = git_repo();
    std::fs::write(
        repo.path().join("rein.json"),
        r#"{"scripts":[{"name":"Hello","command":"true"}],"extra":1}"#,
    )
    .expect("rein.json");
    let mut client = Client::connect(&daemon).await;
    client.hello().await;

    // Not a project yet: the daemon does not read files there.
    let outside = client
        .request(ClientRequest::GetProjectConfig {
            host: host.clone(),
            path: repo.path().to_string_lossy().into_owned(),
        })
        .await
        .expect_err("an unregistered folder is refused");
    assert_eq!(outside.code, ProtoErrorCode::Forbidden, "{outside:?}");

    client
        .request(ClientRequest::AddProject {
            host: host.clone(),
            source: rein_protocol::ProjectSource::Existing {
                path: repo.path().to_string_lossy().into_owned(),
            },
            name: None,
        })
        .await
        .expect("register the project");
    let view = match client
        .request(ClientRequest::GetProjectConfig {
            host: host.clone(),
            path: repo.path().to_string_lossy().into_owned(),
        })
        .await
        .expect("read")
    {
        ResponseBody::ProjectConfig { view } => view,
        other => panic!("unexpected {other:?}"),
    };
    assert!(view.present);
    assert_eq!(
        view.trust,
        Some(rein_protocol::ProjectConfigTrust::Untrusted)
    );
    assert_eq!(view.warnings.len(), 1, "the unknown field is reported");
    let hash = view.hash.clone().expect("hash");

    let run = |hash: String| ClientRequest::RunProjectAction {
        host: host.clone(),
        path: view.path.clone(),
        thread_id: None,
        action: "Hello".into(),
        hash,
        cols: 80,
        rows: 24,
    };
    let refused = client
        .request(run(hash.clone()))
        .await
        .expect_err("not approved yet");
    assert_eq!(refused.code, ProtoErrorCode::Forbidden);

    let stale = client
        .request(ClientRequest::SetProjectConfigTrust {
            host: host.clone(),
            path: view.path.clone(),
            hash: Some("0".repeat(64)),
            worktree_commands: false,
        })
        .await
        .expect_err("an approval must name the current content");
    assert_eq!(stale.code, ProtoErrorCode::Conflict);
    client
        .request(ClientRequest::SetProjectConfigTrust {
            host: host.clone(),
            path: view.path.clone(),
            hash: Some(hash.clone()),
            worktree_commands: false,
        })
        .await
        .expect("approve");
    match client.request(run(hash)).await.expect("run") {
        ResponseBody::ProjectActionRun { run } => {
            assert_eq!(run.action, "Hello");
            assert!(run.terminal_id.is_some());
        }
        other => panic!("unexpected {other:?}"),
    }

    daemon.stop().await;
}

/// The prompts a thread's events carry, in order.
fn prompts_in(events: &[rein_protocol::SeqEvent]) -> Vec<String> {
    events
        .iter()
        .filter_map(|wire| match &wire.event {
            Event::ItemCompleted {
                item:
                    Item::Message {
                        role: MessageRole::User,
                        text,
                        ..
                    },
                ..
            } => Some(text.clone()),
            _ => None,
        })
        .collect()
}

/// One whole (loopback) `GetThread` from the start, newest-turns first when
/// `tail_turns` is given: its events and its `earlier` cut.
async fn read_window(
    client: &mut Client,
    thread_id: &ThreadId,
    tail_turns: Option<u32>,
    before_seq: Option<u64>,
) -> (Vec<rein_protocol::SeqEvent>, Option<u64>) {
    match client
        .request(ClientRequest::GetThread {
            thread_id: thread_id.clone(),
            since_seq: 0,
            skip_summaries: true,
            tail_turns,
            before_seq,
        })
        .await
        .expect("get thread")
    {
        ResponseBody::Thread {
            events,
            earlier,
            more,
            ..
        } => {
            assert!(!more, "a loopback read is never paged");
            (events, earlier)
        }
        other => panic!("unexpected get response: {other:?}"),
    }
}

/// A thread read newest-turns first (ADR-229) over the wire: `hello` reports
/// `thread_tail`, a `tail_turns` read answers with the newest turns and an
/// `earlier` cut, and `before_seq` pages below it read exactly the rest.
#[tokio::test]
async fn a_tail_read_and_its_older_pages_join_into_the_whole_thread() {
    let daemon = boot().await;
    let host = host_id_for(&daemon).await;

    let mut client = Client::connect(&daemon).await;
    let hello = client.hello().await;
    assert!(
        matches!(
            hello,
            ResponseBody::Hello {
                thread_tail: true,
                ..
            }
        ),
        "{hello:?}"
    );
    let summary = create_with_host(&mut client, host, "turn 0", HarnessKind::ClaudeCode).await;
    let thread_id = summary.thread_id.clone();
    client.wait_for_turn_completed().await;
    client.wait_for_tab(ThreadTab::Done).await;
    for turn in 1..4 {
        client
            .request(ClientRequest::SendMessage {
                thread_id: thread_id.clone(),
                text: format!("turn {turn}"),
                attachments: Vec::new(),
                steer: false,
                turn_id: None,
                client_message_id: None,
            })
            .await
            .expect("send");
        client.wait_for_turn_completed().await;
        client.wait_for_tab(ThreadTab::Done).await;
    }

    let (whole, none) = read_window(&mut client, &thread_id, None, None).await;
    assert_eq!(none, None, "a plain read leaves nothing out");
    assert_eq!(prompts_in(&whole), ["turn 0", "turn 1", "turn 2", "turn 3"]);

    let (tail, earlier) = read_window(&mut client, &thread_id, Some(2), None).await;
    let earlier = earlier.expect("the tail leaves older turns out");
    assert_eq!(prompts_in(&tail), ["turn 2", "turn 3"]);
    assert!(tail.iter().all(|wire| wire.seq >= earlier));

    // One older page of one turn, then the rest below it.
    let (page, below) = read_window(&mut client, &thread_id, Some(1), Some(earlier)).await;
    let below = below.expect("turn 0 is still older");
    assert!(below < earlier, "the cut moves down");
    assert_eq!(prompts_in(&page), ["turn 1"]);
    assert!(
        page.iter()
            .all(|wire| below <= wire.seq && wire.seq < earlier)
    );
    let (oldest, end) = read_window(&mut client, &thread_id, Some(1), Some(below)).await;
    assert_eq!(end, None, "nothing is left below the first turn");
    assert_eq!(prompts_in(&oldest), ["turn 0"]);

    // The pages join into the whole thread, nothing twice or missed (up to
    // where the whole read ended; the ticker may have written more since).
    let end = whole.last().map_or(0, |wire| wire.seq);
    let joined: Vec<u64> = oldest
        .iter()
        .chain(&page)
        .chain(&tail)
        .map(|wire| wire.seq)
        .filter(|seq| *seq <= end)
        .collect();
    let whole: Vec<u64> = whole.iter().map(|wire| wire.seq).collect();
    assert_eq!(joined, whole);

    daemon.stop().await;
}
