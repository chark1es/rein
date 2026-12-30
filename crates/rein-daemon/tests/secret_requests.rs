//! Secret cards end to end (ADR-151).
//!
//! A real daemon runs a FakeHarness session whose turn stays open. The test
//! calls `rein__request_secret` through the hub's HTTP endpoint with the
//! session's own token, answers the card through the client protocol, and
//! checks what the agent gets back, what the thread records, and that the
//! value is nowhere on disk or in the logs except its own owner-only file.

use std::io::Write;
use std::sync::{Arc, Mutex, OnceLock};
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use rein_core::LifecycleSettings;
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::threads::{NewThread, ThreadManager, ThreadManagerOptions};
use rein_harness::{FakeHarness, SessionMcp};
use rein_protocol::{
    ClientFrame, ClientRequest, DeviceId, DeviceInfo, Event, HarnessKind, HostId, ProtoError,
    ProtoErrorCode, ResponseBody, RuntimeMode, SecretAnswer, SecretRequest, SecretRequestStatus,
    SecretValues, ServerFrame, ThreadId,
};
use serde_json::{Value, json};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

/// Every log line any daemon in this test binary writes, at `--log-level
/// trace` with module directives that ask the WebSocket crates for their
/// frame dumps too.
fn logs() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        use tracing_subscriber::Layer as _;
        use tracing_subscriber::layer::SubscriberExt as _;
        use tracing_subscriber::util::SubscriberInitExt as _;
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::clone(&buffer);
        // The daemon's own filters at their most verbose: a more specific
        // directive must not lift the frame ceiling (GPT P0).
        let _ = tracing_subscriber::registry()
            .with(rein_daemon::frame_ceiling())
            .with(
                tracing_subscriber::fmt::layer()
                    .with_ansi(false)
                    .with_writer(move || Capture(Arc::clone(&writer)))
                    .with_filter(rein_daemon::log_filter(
                        "trace,tungstenite=trace,tungstenite::protocol=trace,\
                         tokio_tungstenite=trace,tokio_tungstenite::compat=trace",
                    )),
            )
            .try_init();
        buffer
    })
}

/// Whether the log capture holds `needle`, with the offending lines.
fn logged(needle: &str) -> Vec<String> {
    let logs = String::from_utf8_lossy(&logs().lock().unwrap()).into_owned();
    logs.lines()
        .filter(|line| line.contains(needle))
        .map(|line| line.replace(needle, "<SECRET>").chars().take(400).collect())
        .collect()
}

struct Capture(Arc<Mutex<Vec<u8>>>);

impl Write for Capture {
    fn write(&mut self, bytes: &[u8]) -> std::io::Result<usize> {
        self.0.lock().unwrap().extend_from_slice(bytes);
        Ok(bytes.len())
    }

    fn flush(&mut self) -> std::io::Result<()> {
        Ok(())
    }
}

struct TestDaemon {
    addr: std::net::SocketAddr,
    token: String,
    dir: tempfile::TempDir,
    manager: Arc<ThreadManager>,
    host: HostId,
    mcp: SessionMcp,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl TestDaemon {
    fn mcp_url(&self) -> String {
        format!("http://{}/mcp", self.addr)
    }

    /// Stops the daemon and hands back its data directory, so a test can
    /// read everything it wrote.
    async fn stop(self) -> tempfile::TempDir {
        let TestDaemon {
            dir,
            manager,
            shutdown,
            task,
            ..
        } = self;
        manager.shutdown().await;
        if let Some(shutdown) = shutdown {
            let _ = shutdown.send(());
        }
        let _ = task.await;
        dir
    }
}

async fn boot(fake: FakeHarness) -> TestDaemon {
    logs();
    let dir = tempfile::tempdir().expect("tempdir");
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "trace".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    };
    let options = ThreadManagerOptions {
        settings: LifecycleSettings::default()
            .with_working_exit_grace(chrono::TimeDelta::milliseconds(80))
            .with_stale_bypass(chrono::TimeDelta::seconds(60)),
        tick_interval: Duration::from_millis(20),
        clock: None,
    };
    let (fake, mcp) = fake.with_mcp_injection();
    let daemon = DaemonBuilder::new(config)
        .without_title_agents()
        .with_harness(Arc::new(fake))
        .with_lifecycle(options)
        .build()
        .await
        .expect("build daemon");
    let manager = daemon.manager();
    let token = TokenStore::new(dir.path())
        .load()
        .expect("read token")
        .expect("token exists");
    let bound = daemon.bind().await.expect("bind daemon");
    let addr = bound.local_addr();
    let host = bound.host_inventory().local_id();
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
        dir,
        manager,
        host,
        mcp,
        shutdown: Some(shutdown),
        task,
    }
}

fn new_thread(host: &HostId, workspace: &std::path::Path) -> NewThread {
    NewThread {
        thread_id: None,
        parent_thread_id: None,
        subagent_id: None,
        host: host.clone(),
        harness: HarnessKind::ClaudeCode,
        agent_id: None,
        workspace_path: workspace.display().to_string(),
        model: "default".into(),
        prompt: "deploy the app".into(),
        attachments: Vec::new(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        reasoning_effort: None,
        fast: false,
        worktree: None,
        start_from_origin: false,
        chat: false,
        start_id: None,
    }
}

/// A thread whose first turn stays open until the gate is released, and the
/// MCP token its session was given.
async fn running_thread(daemon: &TestDaemon, workspace: &std::path::Path) -> (ThreadId, String) {
    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, workspace))
        .await
        .expect("create thread");
    let started = Instant::now();
    let token = loop {
        if let Some(token) = daemon
            .mcp
            .get()
            .first()
            .and_then(|injection| injection.token.clone())
        {
            break token;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the session never got its MCP token"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    while !daemon.manager.turn_in_flight(&thread.thread_id).await {
        assert!(started.elapsed() < Duration::from_secs(10), "no turn ran");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    (thread.thread_id, token)
}

/// Calls `rein__request_secret` in the background; the card waits for us.
fn ask(daemon: &TestDaemon, token: &str, arguments: Value) -> JoinHandle<Value> {
    let url = daemon.mcp_url();
    let token = token.to_owned();
    tokio::spawn(async move {
        let client = reqwest::Client::builder()
            .timeout(Duration::from_secs(60))
            .build()
            .expect("client");
        let body = client
            .post(&url)
            .bearer_auth(&token)
            .json(&json!({
                "jsonrpc": "2.0",
                "id": 7,
                "method": "tools/call",
                "params": {"name": "rein__request_secret", "arguments": arguments},
            }))
            .send()
            .await
            .expect("send")
            .json::<Value>()
            .await
            .expect("json");
        body["result"]["structuredContent"].clone()
    })
}

/// The next card the thread opens.
async fn next_card(
    events: &mut tokio::sync::broadcast::Receiver<rein_daemon::journal::WireEvent>,
) -> SecretRequest {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(wire) = events.recv().await
                && let Event::SecretRequested { request, .. } = wire.event
            {
                return request;
            }
        }
    })
    .await
    .expect("no card opened")
}

async fn resolution(
    events: &mut tokio::sync::broadcast::Receiver<rein_daemon::journal::WireEvent>,
    request_id: &str,
) -> SecretRequestStatus {
    tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(wire) = events.recv().await
                && let Event::SecretRequestResolved {
                    request_id: id,
                    status,
                    ..
                } = wire.event
                && id == request_id
            {
                return status;
            }
        }
    })
    .await
    .expect("the card never ended")
}

struct Client {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
}

impl Client {
    async fn connect(daemon: &TestDaemon) -> Self {
        let url = format!("ws://{}/ws?token={}", daemon.addr, daemon.token);
        let (ws, _) = connect_async(url).await.expect("connect");
        let mut client = Self { ws, next_id: 1 };
        client
            .request(ClientRequest::Hello {
                protocol_version: rein_protocol::PROTOCOL_VERSION,
                device: DeviceInfo {
                    device_id: DeviceId::new("dev_test"),
                    name: "integration test".into(),
                    platform: "linux".into(),
                    app_version: "0.1.0".into(),
                },
            })
            .await
            .expect("hello");
        client
    }

    async fn request(&mut self, body: ClientRequest) -> Result<ResponseBody, ProtoError> {
        let id = self.next_id;
        self.next_id += 1;
        self.ws
            .send(Message::Text(
                serde_json::to_string(&ClientFrame { id, body })
                    .unwrap()
                    .into(),
            ))
            .await
            .expect("send");
        loop {
            let message = tokio::time::timeout(Duration::from_secs(30), self.ws.next())
                .await
                .expect("timed out")
                .expect("closed")
                .expect("websocket error");
            if let Message::Text(text) = message
                && let ServerFrame::Response {
                    id: answered,
                    result,
                } = serde_json::from_str(&text).expect("frame")
                && answered == id
            {
                return result;
            }
        }
    }
}

fn save(pairs: &[(&str, &str)]) -> SecretAnswer {
    SecretAnswer::Save {
        values: SecretValues(
            pairs
                .iter()
                .map(|(name, value)| ((*name).to_owned(), (*value).to_owned()))
                .collect(),
        ),
    }
}

/// Every file under `dir` but the delivered secret files, read whole.
fn contains_anywhere(dir: &std::path::Path, needle: &[u8], skip: &std::path::Path) -> Vec<String> {
    let mut found = Vec::new();
    let mut stack = vec![dir.to_path_buf()];
    while let Some(path) = stack.pop() {
        if path.starts_with(skip) {
            continue;
        }
        if path.is_dir() {
            if let Ok(entries) = std::fs::read_dir(&path) {
                stack.extend(entries.flatten().map(|entry| entry.path()));
            }
        } else if let Ok(bytes) = std::fs::read(&path)
            && bytes.windows(needle.len()).any(|window| window == needle)
        {
            found.push(path.display().to_string());
        }
    }
    found
}

#[tokio::test]
async fn a_saved_card_hands_the_agent_a_file_and_the_value_goes_nowhere_else() {
    let (fake, gate) = FakeHarness::new().with_completion_gate();
    let daemon = boot(fake).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let (thread_id, token) = running_thread(&daemon, workspace.path()).await;
    let mut events = daemon.manager.subscribe();

    let call = ask(
        &daemon,
        &token,
        json!({
            "label": "Deploy token",
            "reason": "The deploy script needs it.",
            "url": "https://example.com/tokens",
        }),
    );
    let card = next_card(&mut events).await;
    assert_eq!(card.label, "Deploy token");
    assert_eq!(card.fields.len(), 1);
    assert_eq!(card.url.as_deref(), Some("https://example.com/tokens"));
    // The thread waits on the person like a question: "Needs input" on every
    // device, and a restart's continuation sees the wait (both seats).
    let summary = daemon
        .manager
        .thread_summary(&thread_id)
        .await
        .expect("summary");
    assert_eq!(
        summary.agent_state,
        rein_protocol::AgentState::AwaitingApproval
    );

    // Built at runtime; never a credential-shaped literal.
    let secret = ["dpl", &"X4k".repeat(10), "end"].concat();
    let mut client = Client::connect(&daemon).await;
    let answered = client
        .request(ClientRequest::AnswerSecretRequest {
            thread_id: thread_id.clone(),
            request_id: card.request_id.clone(),
            answer: save(&[("value", &format!("  {secret}\n"))]),
        })
        .await
        .expect("answered");
    assert_eq!(answered, ResponseBody::Ack);
    assert_eq!(
        resolution(&mut events, &card.request_id).await,
        SecretRequestStatus::Saved
    );
    let summary = daemon
        .manager
        .thread_summary(&thread_id)
        .await
        .expect("summary");
    assert_ne!(
        summary.agent_state,
        rein_protocol::AgentState::AwaitingApproval
    );

    let result = call.await.expect("tool call");
    assert_eq!(result["status"], "saved", "{result}");
    let file = std::path::PathBuf::from(result["file"].as_str().expect("file"));
    assert_eq!(
        std::fs::read_to_string(&file).expect("read file"),
        secret,
        "the value is trimmed and delivered verbatim"
    );
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let mode = std::fs::metadata(&file).unwrap().permissions().mode();
        assert_eq!(mode & 0o777, 0o600);
    }
    let files_dir = daemon.dir.path().join("secret-files");
    assert!(file.starts_with(&files_dir));

    // A second answer to the same card is refused, and so is one for a card
    // that never existed.
    let again = client
        .request(ClientRequest::AnswerSecretRequest {
            thread_id: thread_id.clone(),
            request_id: card.request_id.clone(),
            answer: SecretAnswer::Decline,
        })
        .await
        .expect_err("already answered");
    assert_eq!(again.code, ProtoErrorCode::NotFound);

    // Nothing but the delivered file holds the value: not the journal (its
    // WAL included), not any other file in the data directory, not a log
    // line. The card's label is in the journal, which shows the scan reads
    // it.
    assert!(
        !contains_anywhere(daemon.dir.path(), b"Deploy token", &files_dir).is_empty(),
        "the journal should record the card"
    );
    let leaked = contains_anywhere(daemon.dir.path(), secret.as_bytes(), &files_dir);
    assert!(leaked.is_empty(), "the value was written to {leaked:?}");
    assert!(
        !logs().lock().unwrap().is_empty(),
        "the log capture saw nothing"
    );
    let lines = logged(&secret);
    assert!(lines.is_empty(), "the value reached log lines: {lines:#?}");

    // The agent prints the value (the fake harness repeats each message, so
    // the next message carries it): its streamed reply shows it redacted.
    gate.release();
    let mut events = daemon.manager.subscribe();
    daemon
        .manager
        .send_message(&thread_id, format!("use {secret} now"), Vec::new())
        .await
        .expect("send");
    let echoed = tokio::time::timeout(Duration::from_secs(10), async {
        let mut text = String::new();
        loop {
            if let Ok(wire) = events.recv().await
                && wire.thread_id == thread_id
            {
                match wire.event {
                    Event::MessageDelta { text: chunk, .. } => text.push_str(&chunk),
                    Event::TurnCompleted { .. } if !text.is_empty() => return text,
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("the echo turn finished");
    assert!(echoed.contains("[redacted]"), "{echoed}");
    assert!(!echoed.contains(&secret), "{echoed}");

    let _ = daemon.stop().await;
}

#[tokio::test]
async fn declined_timed_out_and_ended_cards_tell_the_agent_what_happened() {
    let (fake, gate) = FakeHarness::new().with_completion_gate();
    let daemon = boot(fake).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let (thread_id, token) = running_thread(&daemon, workspace.path()).await;
    let mut events = daemon.manager.subscribe();
    let mut client = Client::connect(&daemon).await;

    // Declined, with a retry key: the same key gets the same answer and no
    // second card.
    let call = ask(
        &daemon,
        &token,
        json!({
            "label": "Sign-in",
            "reason": "To publish.",
            "fields": [
                {"name": "email", "label": "Email", "secret": false},
                {"name": "password", "label": "Password"}
            ],
            "client_request_id": "publish-1"
        }),
    );
    let card = next_card(&mut events).await;
    assert_eq!(
        card.fields
            .iter()
            .map(|field| field.secret)
            .collect::<Vec<_>>(),
        [false, true]
    );
    // An answer for other fields is refused and the card keeps waiting.
    let mismatch = client
        .request(ClientRequest::AnswerSecretRequest {
            thread_id: thread_id.clone(),
            request_id: card.request_id.clone(),
            answer: save(&[("email", "a@b.c")]),
        })
        .await
        .expect_err("fields mismatch");
    assert_eq!(mismatch.code, ProtoErrorCode::InvalidRequest);
    client
        .request(ClientRequest::AnswerSecretRequest {
            thread_id: thread_id.clone(),
            request_id: card.request_id.clone(),
            answer: SecretAnswer::Decline,
        })
        .await
        .expect("declined");
    assert_eq!(
        resolution(&mut events, &card.request_id).await,
        SecretRequestStatus::Declined
    );
    let result = call.await.expect("call");
    assert_eq!(result["status"], "declined", "{result}");
    assert!(result["note"].as_str().unwrap().contains("Don't ask"));
    let again = ask(
        &daemon,
        &token,
        json!({"label": "Sign-in", "reason": "To publish.", "client_request_id": "publish-1"}),
    )
    .await
    .expect("retry");
    assert_eq!(again["status"], "declined");

    // Nobody answers in time.
    let call = ask(
        &daemon,
        &token,
        json!({"label": "Token", "reason": "Needed.", "timeout_ms": 1000}),
    );
    let card = next_card(&mut events).await;
    assert_eq!(
        resolution(&mut events, &card.request_id).await,
        SecretRequestStatus::TimedOut
    );
    assert_eq!(call.await.expect("call")["status"], "timed_out");
    let late = client
        .request(ClientRequest::AnswerSecretRequest {
            thread_id: thread_id.clone(),
            request_id: card.request_id.clone(),
            answer: save(&[("value", "late-value")]),
        })
        .await
        .expect_err("too late");
    assert_eq!(late.code, ProtoErrorCode::NotFound);

    // The turn ends while the card waits: it is cancelled.
    let call = ask(
        &daemon,
        &token,
        json!({"label": "Token", "reason": "Needed."}),
    );
    let card = next_card(&mut events).await;
    gate.release();
    assert_eq!(
        resolution(&mut events, &card.request_id).await,
        SecretRequestStatus::Cancelled
    );
    assert_eq!(call.await.expect("call")["status"], "cancelled");

    // Bad arguments never open a card.
    let refused = ask(
        &daemon,
        &token,
        json!({"label": "Token", "reason": "Needed.", "url": "javascript:alert(1)"}),
    )
    .await
    .expect("call");
    assert!(refused.is_null(), "a bad url opened a card: {refused}");
    let _ = daemon.stop().await;
}

/// Both seats: a value the agent streams back across several pieces is never
/// published in part: not live, not in the journal, not in a replay, and not
/// in what a guest or the app's offline copy would receive.
#[tokio::test]
async fn a_value_streamed_in_pieces_never_leaves_the_daemon() {
    let (fake, gate) = FakeHarness::new().with_completion_gate();
    let (fake, injector) = fake.with_event_injector();
    let daemon = boot(fake).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let (thread_id, token) = running_thread(&daemon, workspace.path()).await;
    let mut events = daemon.manager.subscribe();
    let call = ask(
        &daemon,
        &token,
        json!({"label": "API key", "reason": "The client needs it."}),
    );
    let card = next_card(&mut events).await;
    let secret = ["stm", &"P6j".repeat(10), "fin"].concat();
    let mut client = Client::connect(&daemon).await;
    client
        .request(ClientRequest::AnswerSecretRequest {
            thread_id: thread_id.clone(),
            request_id: card.request_id.clone(),
            answer: save(&[("value", &secret)]),
        })
        .await
        .expect("answered");
    assert_eq!(call.await.expect("call")["status"], "saved");

    // The agent echoes it in three pieces, each in its own gather window.
    let pieces = [
        format!("the key is {}", &secret[..12]),
        secret[12..24].to_owned(),
        format!("{} and done", &secret[24..]),
    ];
    let mut live = daemon.manager.subscribe();
    for piece in &pieces {
        injector.emit(rein_harness::HarnessEvent::TextDelta {
            text: piece.clone(),
        });
        tokio::time::sleep(Duration::from_millis(200)).await;
    }
    gate.release();
    let streamed = tokio::time::timeout(Duration::from_secs(10), async {
        let mut deltas = Vec::new();
        loop {
            if let Ok(wire) = live.recv().await
                && wire.thread_id == thread_id
            {
                match wire.event {
                    Event::MessageDelta { text, .. } => deltas.push(text),
                    Event::TurnCompleted { .. } => return deltas,
                    _ => {}
                }
            }
        }
    })
    .await
    .expect("the turn finished");
    assert!(streamed.len() >= 2, "the echo was not split: {streamed:?}");
    let fragments = [&secret[..12], &secret[12..24], &secret[24..]];
    let joined = streamed.concat();
    assert!(
        joined.contains("the key is [redacted] and done"),
        "{joined}"
    );
    for fragment in fragments {
        assert!(
            !joined.contains(fragment),
            "a piece of the value was published: {joined}"
        );
    }

    // A replay from the start of the journal holds no piece of it either.
    let mut replay = Client::connect(&daemon).await;
    // Sent by hand: the replay can stream before the response, and every
    // frame is kept.
    replay
        .ws
        .send(Message::Text(
            serde_json::to_string(&ClientFrame {
                id: 99,
                body: ClientRequest::Subscribe {
                    watch_damaged_threads: None,
                    since_boot_id: None,
                    topics: vec![rein_protocol::Topic::All],
                    since_seq: Some(0),
                    accepts_snapshot: false,
                    thread_ids: None,
                },
            })
            .unwrap()
            .into(),
        ))
        .await
        .expect("subscribe");
    let mut replayed = String::new();
    while let Ok(Some(Ok(Message::Text(text)))) =
        tokio::time::timeout(Duration::from_millis(800), replay.ws.next()).await
    {
        replayed.push_str(&text);
    }
    assert!(replayed.contains("[redacted]"), "the replay held no echo");
    for fragment in fragments {
        assert!(
            !replayed.contains(fragment),
            "the replay held a piece of the value"
        );
    }

    let files_dir = daemon.dir.path().join("secret-files");
    let dir = daemon.stop().await;
    for fragment in fragments {
        let leaked = contains_anywhere(dir.path(), fragment.as_bytes(), &files_dir);
        assert!(
            leaked.is_empty(),
            "a piece of the value was written to {leaked:?}"
        );
        let lines = logged(fragment);
        assert!(
            lines.is_empty(),
            "a piece of the value was logged: {lines:#?}"
        );
    }
}

/// GPT P0: a Codex MCP tool call copies its arguments into the transcript.
/// A delivered value passed as `access_key_id` or `session_id` never reaches
/// the live stream, a replay, the journal or the logs, whatever the key.
#[tokio::test]
async fn a_value_in_tool_arguments_never_leaves_the_daemon_whatever_its_key() {
    let (fake, gate) = FakeHarness::new().with_completion_gate();
    let (fake, injector) = fake.with_event_injector();
    let daemon = boot(fake).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let (thread_id, token) = running_thread(&daemon, workspace.path()).await;
    let mut events = daemon.manager.subscribe();
    let call = ask(
        &daemon,
        &token,
        json!({"label": "AWS key", "reason": "The deploy needs it."}),
    );
    let card = next_card(&mut events).await;
    let secret = ["akv", &"R7t".repeat(10)].concat();
    let mut client = Client::connect(&daemon).await;
    client
        .request(ClientRequest::AnswerSecretRequest {
            thread_id: thread_id.clone(),
            request_id: card.request_id.clone(),
            answer: save(&[("value", &secret)]),
        })
        .await
        .expect("answered");
    assert_eq!(call.await.expect("call")["status"], "saved");

    let mut live = daemon.manager.subscribe();
    let tool_call = rein_protocol::ToolCall {
        tool_call_id: "call_mcp_1".into(),
        name: "mcp__aws__assume_role".into(),
        status: rein_protocol::ToolCallStatus::Completed,
        summary: "assume_role".into(),
        input: Some(json!({
            "access_key_id": secret,
            "session_id": secret,
            "credentials": {"id": secret},
        })),
        output: Some("ok".into()),
        started_at: chrono::Utc::now(),
        completed_at: Some(chrono::Utc::now()),
        stats: None,
        is_command: None,
        mcp_app: None,
    };
    injector.emit(rein_harness::HarnessEvent::ToolCall { tool_call });
    gate.release();
    let published = tokio::time::timeout(Duration::from_secs(10), async {
        let mut published = String::new();
        loop {
            if let Ok(wire) = live.recv().await
                && wire.thread_id == thread_id
            {
                published.push_str(&serde_json::to_string(&wire.event).unwrap());
                if matches!(wire.event, Event::TurnCompleted { .. }) {
                    return published;
                }
            }
        }
    })
    .await
    .expect("the turn finished");
    assert!(
        published.contains("call_mcp_1"),
        "the call was not published"
    );
    assert!(!published.contains(&secret), "{published}");
    assert!(published.contains("[redacted]"), "{published}");

    let mut replay = Client::connect(&daemon).await;
    replay
        .ws
        .send(Message::Text(
            serde_json::to_string(&ClientFrame {
                id: 99,
                body: ClientRequest::Subscribe {
                    watch_damaged_threads: None,
                    since_boot_id: None,
                    topics: vec![rein_protocol::Topic::All],
                    since_seq: Some(0),
                    accepts_snapshot: false,
                    thread_ids: None,
                },
            })
            .unwrap()
            .into(),
        ))
        .await
        .expect("subscribe");
    let mut replayed = String::new();
    while let Ok(Some(Ok(Message::Text(text)))) =
        tokio::time::timeout(Duration::from_millis(800), replay.ws.next()).await
    {
        replayed.push_str(&text);
    }
    assert!(replayed.contains("call_mcp_1"), "the replay held no call");
    assert!(!replayed.contains(&secret), "the replay held the value");

    let files_dir = daemon.dir.path().join("secret-files");
    let dir = daemon.stop().await;
    let leaked = contains_anywhere(dir.path(), secret.as_bytes(), &files_dir);
    assert!(leaked.is_empty(), "the value was written to {leaked:?}");
    let lines = logged(&secret);
    assert!(lines.is_empty(), "the value was logged: {lines:#?}");
}

/// GPT P1: a retry key belongs to the turn that used it. An overlapping call
/// with the same key waits for the first card instead of opening a second;
/// a later turn (a new harness session included) asks the person again.
#[tokio::test]
async fn retry_keys_share_one_card_per_turn_and_never_cross_turns() {
    let (fake, gate) = FakeHarness::new().with_later_completion_gate();
    let daemon = boot(fake).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let thread = daemon
        .manager
        .create_thread(new_thread(&daemon.host, workspace.path()))
        .await
        .expect("create thread");
    let thread_id = thread.thread_id;
    let token = {
        let started = Instant::now();
        loop {
            if let Some(token) = daemon
                .mcp
                .get()
                .first()
                .and_then(|injection| injection.token.clone())
            {
                break token;
            }
            assert!(started.elapsed() < Duration::from_secs(10), "no MCP token");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    };
    // The first turn finishes on its own; the second stays open.
    let started = Instant::now();
    while daemon.manager.turn_in_flight(&thread_id).await {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the first turn never ended"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let mut events = daemon.manager.subscribe();
    daemon
        .manager
        .send_message(&thread_id, "second".into(), Vec::new())
        .await
        .expect("send");
    while !daemon.manager.turn_in_flight(&thread_id).await {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "no second turn"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let arguments = json!({"label": "Token", "reason": "Needed.", "client_request_id": "k-1"});
    let first = ask(&daemon, &token, arguments.clone());
    let card = next_card(&mut events).await;
    let second = ask(&daemon, &token, arguments.clone());
    // No second card opens while the first waits.
    let extra = tokio::time::timeout(Duration::from_millis(500), next_card(&mut events)).await;
    assert!(extra.is_err(), "an overlapping call opened a second card");
    let secret = ["rty", &"N3b".repeat(8)].concat();
    let mut client = Client::connect(&daemon).await;
    client
        .request(ClientRequest::AnswerSecretRequest {
            thread_id: thread_id.clone(),
            request_id: card.request_id.clone(),
            answer: save(&[("value", &secret)]),
        })
        .await
        .expect("answered");
    let first = first.await.expect("first");
    let second = second.await.expect("second");
    assert_eq!(first["status"], "saved", "{first}");
    assert_eq!(first, second, "the joined call got another answer");

    // Once that turn has ended, the same key never hands the file out
    // again: a later turn (or another harness in this thread) must ask the
    // person, and with no turn running there is nobody to ask.
    gate.release();
    let started = Instant::now();
    while daemon.manager.turn_in_flight(&thread_id).await {
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "the turn never ended"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    }
    let later = ask(&daemon, &token, arguments).await.expect("later");
    assert_eq!(
        later["status"], "cancelled",
        "a later call reused the file: {later}"
    );
    let _ = daemon.stop().await;
}

/// Both seats: a subagent's card shows on its parent too, which waits on the
/// person ("Needs input") like it does for a child's approval. An answer
/// from the parent reaches the child that asked, and both cards settle.
#[tokio::test]
async fn a_subagent_card_shows_on_its_parent_and_the_answer_reaches_the_child() {
    let (fake, gate) = FakeHarness::new().with_completion_gate();
    let daemon = boot(fake).await;
    let workspace = tempfile::tempdir().expect("workspace");
    let (parent_id, _parent_token) = running_thread(&daemon, workspace.path()).await;
    let mut child = new_thread(&daemon.host, workspace.path());
    child.parent_thread_id = Some(parent_id.clone());
    child.prompt = "child task".into();
    let child = daemon
        .manager
        .create_thread(child)
        .await
        .expect("create child");
    let child_id = child.thread_id;
    let started = Instant::now();
    let child_token = loop {
        if let Some(token) = daemon
            .mcp
            .get()
            .get(1)
            .and_then(|injection| injection.token.clone())
        {
            break token;
        }
        assert!(
            started.elapsed() < Duration::from_secs(10),
            "no child token"
        );
        tokio::time::sleep(Duration::from_millis(20)).await;
    };
    while !daemon.manager.turn_in_flight(&child_id).await {
        assert!(started.elapsed() < Duration::from_secs(10), "no child turn");
        tokio::time::sleep(Duration::from_millis(20)).await;
    }

    let mut events = daemon.manager.subscribe();
    let call = ask(
        &daemon,
        &child_token,
        json!({"label": "Registry token", "reason": "To publish the package."}),
    );
    // The card opens on the child and on the parent.
    let mut shown_on = Vec::new();
    let card = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            if let Ok(wire) = events.recv().await
                && let Event::SecretRequested { request, .. } = wire.event
            {
                shown_on.push(wire.thread_id.clone());
                if shown_on.len() == 2 {
                    return request;
                }
            }
        }
    })
    .await
    .expect("the card did not open on both threads");
    assert!(
        shown_on.contains(&child_id) && shown_on.contains(&parent_id),
        "{shown_on:?}"
    );
    let parent = daemon
        .manager
        .thread_summary(&parent_id)
        .await
        .expect("parent");
    assert_eq!(
        parent.agent_state,
        rein_protocol::AgentState::AwaitingApproval
    );

    // Answered from the parent's copy, the value goes to the child's agent.
    let secret = ["sub", &"G4h".repeat(8)].concat();
    let mut client = Client::connect(&daemon).await;
    client
        .request(ClientRequest::AnswerSecretRequest {
            thread_id: parent_id.clone(),
            request_id: card.request_id.clone(),
            answer: save(&[("value", &secret)]),
        })
        .await
        .expect("answered from the parent");
    let result = call.await.expect("call");
    assert_eq!(result["status"], "saved", "{result}");
    let mut settled = Vec::new();
    tokio::time::timeout(Duration::from_secs(10), async {
        while settled.len() < 2 {
            if let Ok(wire) = events.recv().await
                && let Event::SecretRequestResolved {
                    request_id, status, ..
                } = wire.event
                && request_id == card.request_id
            {
                assert_eq!(status, SecretRequestStatus::Saved);
                settled.push(wire.thread_id.clone());
            }
        }
    })
    .await
    .expect("both cards settle");
    let parent = daemon
        .manager
        .thread_summary(&parent_id)
        .await
        .expect("parent");
    assert_ne!(
        parent.agent_state,
        rein_protocol::AgentState::AwaitingApproval
    );
    gate.release();
    let _ = daemon.stop().await;
}
