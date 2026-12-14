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

/// Every log line any daemon in this test binary writes, at `--log-level trace`.
fn logs() -> &'static Arc<Mutex<Vec<u8>>> {
    static LOGS: OnceLock<Arc<Mutex<Vec<u8>>>> = OnceLock::new();
    LOGS.get_or_init(|| {
        let buffer = Arc::new(Mutex::new(Vec::new()));
        let writer = Arc::clone(&buffer);
        // The daemon's own filter at its most verbose.
        let _ = tracing_subscriber::fmt()
            .with_env_filter(rein_daemon::log_filter("trace"))
            .with_ansi(false)
            .with_writer(move || Capture(Arc::clone(&writer)))
            .try_init();
        buffer
    })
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
    let logs = String::from_utf8_lossy(&logs().lock().unwrap()).into_owned();
    assert!(!logs.is_empty(), "the log capture saw nothing");
    let lines: Vec<String> = logs
        .lines()
        .filter(|line| line.contains(&secret))
        .map(|line| {
            line.replace(&secret, "<SECRET>")
                .chars()
                .take(400)
                .collect()
        })
        .collect();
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
