//! End-to-end tests for the Noise-encrypted multipath transport.
//!
//! These boot a real daemon with `FakeHarness`, dial its `/secure` route with a
//! real WebSocket, and drive the same protocol requests the plain `/ws` route
//! accepts. Nothing is mocked below the Noise layer: the handshake, session
//! framing and daemon session registry are the shipping implementations.

use std::collections::VecDeque;
use std::sync::Arc;
use std::time::Duration;

use rein_core::LifecycleSettings;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::network_access::NetworkAccess;
use rein_daemon::remote::DeviceRegistry;
use rein_daemon::schedules::ScheduleService;
use rein_daemon::threads::ThreadManagerOptions;
use rein_harness::{FakeHarness, HarnessEvent};
use rein_protocol::{
    BinaryFrame, BinaryKind, ClientFrame, ClientRequest, DeviceId, DeviceInfo, Event, FsOmitted,
    HarnessKind, HostId, MessageRole, PairScope, ProjectSource, ProtoError, ProtoErrorCode,
    ResponseBody, RuntimeMode, ScheduleDestination, ScheduleDraft, ScheduleSpec, ServerFrame,
    ThreadSummary, TransportPathKind,
};
use rein_transport::client::{Client, ClientConfig, ClientEvent, ClientPath};
use rein_transport::engine::EngineConfig;
use rein_transport::keys::DeviceIdentity;
use rein_transport::server::{SecureOptions, SecureService};
use rein_transport::server_session::PairingPolicy;
use rein_transport::wire::{SESSION_ID_LEN, TOKEN_LEN};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;

struct TestDaemon {
    addr: std::net::SocketAddr,
    service: Arc<SecureService>,
    devices: Arc<DeviceRegistry>,
    /// The scheduled-task service and the values its drafts need.
    schedules: Arc<ScheduleService>,
    host: HostId,
    workspace: std::path::PathBuf,
    /// The network listener, off unless a test turns it on.
    network: Arc<NetworkAccess>,
    dir: Option<tempfile::TempDir>,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl TestDaemon {
    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = self.task.await;
    }
}

/// Boots with every key already on the transport allowlist registered as a
/// full-access direct device, the way a finished pairing would leave it.
async fn boot(service: Arc<SecureService>) -> TestDaemon {
    let devices = Arc::new(DeviceRegistry::in_memory());
    for key in service.allowed_devices() {
        devices
            .insert_direct(key, PairScope::ALL.to_vec())
            .expect("persist");
    }
    boot_with(service, devices).await
}

async fn boot_with(service: Arc<SecureService>, devices: Arc<DeviceRegistry>) -> TestDaemon {
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().to_path_buf();
    boot_at(path, service, devices, Some(dir)).await
}

/// Boots against an existing data directory, optionally owning its tempdir.
async fn boot_at(
    data_dir: std::path::PathBuf,
    service: Arc<SecureService>,
    devices: Arc<DeviceRegistry>,
    owned: Option<tempfile::TempDir>,
) -> TestDaemon {
    boot_with_harness(data_dir, service, devices, owned, FakeHarness::new()).await
}

/// Boots with a harness a test scripted: an event list that never completes a
/// turn leaves a thread running, so later messages really queue.
async fn boot_with_harness(
    data_dir: std::path::PathBuf,
    service: Arc<SecureService>,
    devices: Arc<DeviceRegistry>,
    owned: Option<tempfile::TempDir>,
    harness: FakeHarness,
) -> TestDaemon {
    let workspace = data_dir.clone();
    let config = Config {
        data_dir,
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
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
    let daemon = DaemonBuilder::new(config)
        // Titles never spawn the machine's own claude or codex.
        .without_title_agents()
        .with_harness(Arc::new(harness))
        .with_lifecycle(options)
        .with_secure(Arc::clone(&service))
        .with_devices(Arc::clone(&devices))
        .build()
        .await
        .expect("build daemon");
    let schedules = daemon.schedules();
    let host = daemon.local_host();
    let bound = daemon.bind().await.expect("bind daemon");
    let addr = bound.local_addr();
    let network = bound.network();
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
        service,
        devices,
        schedules,
        host,
        workspace,
        network,
        dir: owned,
        shutdown: Some(shutdown),
        task,
    }
}

struct SecureClient {
    client: Client,
    next_id: u64,
    pending: VecDeque<(u64, Event)>,
    ticket: Option<rein_transport::session::ResumeTicket>,
    /// A text frame being joined from `chunk` envelopes.
    chunk: Option<(u32, String)>,
}

/// Characters per chunked client frame, matching the browser client.
const CLIENT_CHUNK_CHARS: usize = 96 * 1024;

/// One frame the daemon sent over the secure session.
#[derive(Debug)]
enum SecureFrame {
    Text(Box<ServerFrame>),
    Binary(Vec<u8>),
}

impl SecureClient {
    async fn connect(
        daemon: &TestDaemon,
        identity: DeviceIdentity,
        psk: Option<[u8; TOKEN_LEN]>,
    ) -> Self {
        Self::connect_with_session(daemon, identity, psk, [11u8; SESSION_ID_LEN]).await
    }

    /// Connects with an explicit session byte, for a test that needs two
    /// simultaneous identities (a daemon refuses to reuse one session id).
    async fn connect_in(
        daemon: &TestDaemon,
        identity: DeviceIdentity,
        psk: Option<[u8; TOKEN_LEN]>,
        session: u8,
    ) -> Self {
        Self::connect_with_session(daemon, identity, psk, [session; SESSION_ID_LEN]).await
    }

    async fn connect_with_session(
        daemon: &TestDaemon,
        identity: DeviceIdentity,
        psk: Option<[u8; TOKEN_LEN]>,
        session_id: [u8; SESSION_ID_LEN],
    ) -> Self {
        // The shipping LAN cadence: a ping after 500 ms of silence.
        Self::connect_probing(daemon, identity, psk, session_id, 120).await
    }

    /// Connects with the active path pinged after `60 s / divisor` of
    /// silence (the client's path timeout here is 60 s).
    async fn connect_probing(
        daemon: &TestDaemon,
        identity: DeviceIdentity,
        psk: Option<[u8; TOKEN_LEN]>,
        session_id: [u8; SESSION_ID_LEN],
        divisor: u64,
    ) -> Self {
        let mut engine = EngineConfig::new(
            session_id,
            identity,
            daemon.service.public_identity().noise_public,
        );
        engine.psk = psk;
        // These tests boot the daemon in the same process and tokio runtime as
        // the client. On a loaded machine the daemon's CPU work on a large
        // payload (JSON, debug-build Noise on frames up to 512 KiB) can keep the
        // client's liveness tick from running for a second or two. That is not
        // a dead path, so a liveness timeout measured in single seconds would
        // make these framing tests flaky. (The journal itself does not block the
        // runtime: sqlx runs each SQLite connection on its own thread.) Failover timings have their own tests
        // in `rein-transport`; here the timeout only needs to be out of reach.
        engine.path_timeout_ms = 60_000;
        // The active path is pinged after a third of its timeout of silence
        // (ADR-127); the caller picks a cadence instead of the 20 s the long
        // timeout above would give, so the daemon's own idle cut sees real
        // traffic.
        engine.active_probe_divisor = divisor;
        let paths = vec![ClientPath::websocket(
            TransportPathKind::Direct,
            format!("ws://{}/secure", daemon.addr),
        )];
        let mut client = Client::connect(ClientConfig::new(engine, paths)).expect("start client");
        let mut ticket = None;
        let established = tokio::time::timeout(Duration::from_secs(60), async {
            loop {
                match client.recv().await {
                    Some(ClientEvent::Established(value)) => {
                        ticket = Some(value);
                        return;
                    }
                    Some(ClientEvent::Closed { reason }) => {
                        panic!("secure session closed during connect: {reason}")
                    }
                    Some(_) => {}
                    None => panic!("secure client stopped during connect"),
                }
            }
        })
        .await;
        assert!(
            established.is_ok(),
            "timed out waiting for the secure session"
        );
        Self {
            client,
            next_id: 1,
            pending: VecDeque::new(),
            ticket,
            chunk: None,
        }
    }

    async fn send(&mut self, body: ClientRequest) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let frame = ClientFrame { id, body };
        let text = serde_json::to_string(&frame).expect("serialise frame");
        // The browser client splits an oversized request the same way; the
        // daemon joins the pieces before it handles the frame.
        if text.len() <= CLIENT_CHUNK_CHARS {
            self.client
                .send(rein_transport::AppFrame::text(text))
                .await
                .expect("send secure frame");
            return id;
        }
        let total = text.len().div_ceil(CLIENT_CHUNK_CHARS);
        for index in 0..total {
            let start = index * CLIENT_CHUNK_CHARS;
            let end = (start + CLIENT_CHUNK_CHARS).min(text.len());
            let envelope = serde_json::json!({
                "id": id,
                "chunk": {
                    "index": index,
                    "last": index + 1 == total,
                    "data": &text[start..end],
                },
            })
            .to_string();
            assert!(
                envelope.len() <= rein_transport::DEFAULT_MAX_FRAME_BYTES,
                "a client chunk must fit one transport frame"
            );
            self.client
                .send(rein_transport::AppFrame::text(envelope))
                .await
                .expect("send secure chunk");
        }
        id
    }

    async fn read_frame(&mut self) -> ServerFrame {
        loop {
            let text = self.read_raw_text().await;
            if let Some(joined) = self.join_chunk(&text) {
                return serde_json::from_str(&joined).expect("parse joined ServerFrame");
            }
        }
    }

    /// Absorbs one raw text frame; returns the joined text once a chunked
    /// frame is complete, or `None` while pieces are still arriving or when
    /// the frame was an ordinary one.
    fn join_chunk(&mut self, text: &str) -> Option<String> {
        let value: serde_json::Value = serde_json::from_str(text).expect("frame JSON");
        if value.get("kind").and_then(|kind| kind.as_str()) != Some("chunk") {
            return Some(text.to_owned());
        }
        let index = value["index"].as_u64().expect("chunk index") as u32;
        let data = value["data"].as_str().expect("chunk data");
        let last = value["last"].as_bool().expect("chunk last");
        if index == 0 {
            self.chunk = Some((1, data.to_owned()));
        } else if let Some((next, buffer)) = self.chunk.as_mut() {
            assert_eq!(index, *next, "chunks arrive in order");
            buffer.push_str(data);
            *next += 1;
        } else {
            panic!("a chunk arrived without its first piece");
        }
        last.then(|| self.chunk.take().expect("chunk joined").1)
    }

    /// Reads the next frame without assuming it is text, for binary paths.
    async fn next_any(&mut self) -> SecureFrame {
        loop {
            let event = tokio::time::timeout(SECURE_WAIT, self.client.recv())
                .await
                .expect("timed out waiting for a secure frame");
            match event {
                Some(ClientEvent::Frame(frame)) => {
                    return match frame.as_text() {
                        Some(text) => SecureFrame::Text(
                            serde_json::from_str(text).expect("parse ServerFrame"),
                        ),
                        None => SecureFrame::Binary(frame.payload),
                    };
                }
                Some(ClientEvent::Closed { reason }) => {
                    panic!("secure session closed while waiting: {reason}")
                }
                Some(ClientEvent::Error { message, .. }) => {
                    panic!("secure transport error while waiting: {message}")
                }
                Some(ClientEvent::Status(_) | ClientEvent::Established(_)) => {}
                None => panic!("secure client stopped while waiting"),
            }
        }
    }

    /// Writes one upload chunk and reports the daemon's acknowledgement or the
    /// error event it sent instead.
    async fn send_chunk(&mut self, stream_id: u32, seq: u64, payload: &[u8]) -> Result<(), String> {
        let frame = BinaryFrame {
            kind: BinaryKind::BlobChunk,
            stream_id,
            seq,
            payload: payload.to_vec(),
        };
        self.client
            .send(rein_transport::AppFrame::binary(frame.encode()))
            .await
            .expect("send secure chunk");
        loop {
            match self.next_any().await {
                SecureFrame::Binary(bytes) => {
                    let ack = BinaryFrame::decode(&bytes).expect("decode chunk ack");
                    assert_eq!(ack.kind, BinaryKind::Ack, "unexpected binary reply");
                    assert_eq!(ack.stream_id, stream_id);
                    assert_eq!(ack.seq, seq);
                    return Ok(());
                }
                SecureFrame::Text(frame) => match *frame {
                    ServerFrame::Event {
                        event: Event::Error { message, .. },
                        ..
                    } => return Err(message),
                    // Not about this chunk: a host list update, for one.
                    ServerFrame::Event { seq, event } => self.pending.push_back((seq, event)),
                    other => panic!("unexpected reply to a chunk: {other:?}"),
                },
            }
        }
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

    /// Reads the next raw text frame, without parsing it.
    async fn read_raw_text(&mut self) -> String {
        loop {
            let event = tokio::time::timeout(SECURE_WAIT, self.client.recv())
                .await
                .expect("timed out waiting for a raw secure frame");
            match event {
                Some(ClientEvent::Frame(frame)) => match frame.as_text() {
                    Some(text) => return text.to_owned(),
                    None => continue,
                },
                Some(ClientEvent::Closed { reason }) => {
                    panic!("secure session closed while waiting: {reason}")
                }
                Some(ClientEvent::Error { message, .. }) => {
                    panic!("secure transport error while waiting: {message}")
                }
                Some(ClientEvent::Status(_) | ClientEvent::Established(_)) => {}
                None => panic!("secure client stopped while waiting"),
            }
        }
    }

    /// Sends one request and returns every raw text frame read until its
    /// answer, so a test can inspect exactly what crossed the wire.
    async fn request_frames(
        &mut self,
        body: ClientRequest,
    ) -> (Vec<String>, Result<ResponseBody, ProtoError>) {
        let id = self.send(body).await;
        let mut seen = Vec::new();
        let mut joined: Option<String> = None;
        loop {
            let text = self.read_raw_text().await;
            seen.push(text.clone());
            let is_chunk = serde_json::from_str::<serde_json::Value>(&text)
                .ok()
                .is_some_and(|value| {
                    value.get("kind").and_then(|kind| kind.as_str()) == Some("chunk")
                });
            if is_chunk {
                if let Some(assembled) = self.join_chunk(&text) {
                    joined = Some(assembled);
                } else {
                    continue;
                }
            }
            let candidate = joined.take().unwrap_or_else(|| text.clone());
            if let Ok(ServerFrame::Response {
                id: response_id,
                result,
            }) = serde_json::from_str::<ServerFrame>(&candidate)
                && response_id == id
            {
                return (seen, result);
            }
        }
    }

    async fn hello(&mut self) -> ResponseBody {
        self.hello_as("dev_secure").await
    }

    async fn hello_as(&mut self, device_id: &str) -> ResponseBody {
        self.request(ClientRequest::Hello {
            protocol_version: rein_protocol::PROTOCOL_VERSION,
            device: DeviceInfo {
                device_id: DeviceId::new(device_id),
                name: "secure integration test".into(),
                platform: "linux".into(),
                app_version: "0.1.0".into(),
            },
        })
        .await
        .expect("hello over secure transport")
    }

    async fn close(self) {
        self.client.close().await;
    }
}

fn device_identity() -> DeviceIdentity {
    DeviceIdentity::generate().expect("identity")
}

/// How long a test waits for a secure event before calling it lost.
///
/// The daemon boots in this process and shares the client's tokio runtime, so
/// on a loaded machine its CPU work on a large payload can delay the client for
/// a second or more. Every wait here is on an event; this bound only turns a
/// real loss into a failure instead of a hang.
const SECURE_WAIT: Duration = Duration::from_secs(60);

/// Builds the daemon's secure service for these tests.
///
/// The daemon shares this process and runtime with the client, so daemon CPU
/// work on a large payload can pause the transport for longer than the shipping
/// two-second path deadline. This is belt-and-braces for a shared test runtime,
/// not cover for a blocking journal: sqlx runs SQLite on its own threads. These tests check framing, replay, pairing and authorisation,
/// never liveness, so the deadline is pushed out of reach: scheduling noise must
/// not close a live path. Liveness has its own test below, with its own service.
fn secure(mut options: SecureOptions) -> SecureService {
    options.path_timeout = Duration::from_secs(60);
    SecureService::new(options)
}

async fn create_thread_over_secure() -> ThreadSummary {
    let client_identity = device_identity();
    let daemon_identity = device_identity();
    let allowed = PairingPolicy::new([client_identity.public().noise_public]);
    let service = Arc::new(secure(
        SecureOptions::new(daemon_identity).with_policy(allowed),
    ));
    let daemon = boot(Arc::clone(&service)).await;

    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    client.hello().await;
    let host = match client
        .request(ClientRequest::ListHosts)
        .await
        .expect("hosts")
    {
        ResponseBody::Hosts { hosts } => hosts[0].host_id.clone(),
        other => panic!("unexpected host response: {other:?}"),
    };
    let response = client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: "/tmp/rein-secure-workspace".into(),
            model: "fake-model".into(),
            prompt: "created over noise".into(),
            attachments: Vec::new(),
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread over secure transport");
    let summary = match response {
        ResponseBody::ThreadCreated { summary, .. } => summary,
        other => panic!("unexpected CreateThread response: {other:?}"),
    };
    client.close().await;
    daemon.stop().await;
    summary
}

#[tokio::test]
async fn secure_transport_creates_a_thread() {
    let summary = create_thread_over_secure().await;
    assert_eq!(summary.harness, HarnessKind::ClaudeCode);
    assert!(!summary.thread_id.as_str().is_empty());
}

/// A queue can be larger than a paired transport's frame, so the summary only
/// counts it and the contents come in bounded pages.
// Client and daemon share this runtime; give the daemon's CPU work on this
// payload its own workers so the client's transport tasks keep running.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_queue_stays_out_of_the_summary_and_comes_in_pages() {
    let client_identity = device_identity();
    let daemon_identity = device_identity();
    let allowed = PairingPolicy::new([client_identity.public().noise_public]);
    let service = Arc::new(secure(
        SecureOptions::new(daemon_identity).with_policy(allowed),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    for key in service.allowed_devices() {
        devices
            .insert_direct(key, PairScope::ALL.to_vec())
            .expect("persist");
    }
    let dir = tempfile::tempdir().expect("tempdir");
    let workspace = dir.path().to_path_buf();
    // A scripted turn that never completes keeps the thread running, so the
    // messages really wait in the queue.
    let harness = FakeHarness::with_events(vec![HarnessEvent::TextDelta {
        text: "working".into(),
    }]);
    let daemon = boot_with_harness(
        workspace.clone(),
        Arc::clone(&service),
        devices,
        Some(dir),
        harness,
    )
    .await;
    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    client.hello().await;
    let host = host_of(&mut client).await;
    let created = client
        .request(create_thread_in(host, &workspace.display().to_string()))
        .await
        .expect("create");
    let thread_id = match created {
        ResponseBody::ThreadCreated { thread_id, .. } => thread_id,
        other => panic!("unexpected CreateThread response: {other:?}"),
    };

    // Six messages of 120 KiB each: more than two whole frames if they were
    // ever carried together.
    let piece = "q".repeat(120 * 1024);
    let mut expected = Vec::new();
    for index in 0..6 {
        let text = format!("{index}: {piece}");
        expected.push(text.clone());
        client
            .request(ClientRequest::SendMessage {
                thread_id: thread_id.clone(),
                text,
                attachments: Vec::new(),
                steer: false,
                turn_id: None,
                client_message_id: None,
            })
            .await
            .expect("queue the message");
    }

    // The summary that counts them stays small: the rows are not inside it.
    // Under load its upsert can land while a `SendMessage` still waits for its
    // answer, and `request` sets such events aside in `pending`, so look there
    // before reading more frames. The deadline turns a summary that never
    // counts all six into a failure instead of an endless read.
    // (The transport chunks an oversized frame, so the frame size alone would
    // not catch a summary that carried the queue; this measures the summary.)
    let counted = tokio::time::timeout(SECURE_WAIT, async {
        loop {
            let event = match client.pending.pop_front() {
                Some((_, event)) => event,
                None => match client.read_frame().await {
                    ServerFrame::Event { event, .. } => event,
                    _ => continue,
                },
            };
            if let Event::ThreadUpserted(summary) = event
                && summary.thread_id == thread_id
                && summary.queued_count == 6
            {
                break summary;
            }
        }
    })
    .await
    .expect("a thread summary counts every queued message");
    let size = serde_json::to_vec(&counted)
        .expect("serialize the summary")
        .len();
    assert!(
        size < 16 * 1024,
        "a summary of {size} bytes carries far more than counts"
    );

    // The queue comes back in bounded pages, never all at once.
    let mut offset = 0;
    let mut texts = Vec::new();
    let mut pages = 0;
    loop {
        pages += 1;
        let result = client
            .request(ClientRequest::GetThreadQueue {
                thread_id: thread_id.clone(),
                offset,
            })
            .await
            .expect("queue page");
        let page = match result {
            ResponseBody::ThreadQueue {
                queued,
                total,
                next_offset,
                ..
            } => {
                assert_eq!(total, 6);
                assert!(
                    queued.len() <= rein_protocol::QUEUE_PAGE_MESSAGES,
                    "a page is bounded by count"
                );
                texts.extend(queued.iter().map(|message| message.text.clone()));
                next_offset
            }
            other => panic!("unexpected queue response: {other:?}"),
        };
        if page >= 6 {
            break;
        }
        assert!(page > offset, "a page must make progress");
        offset = page;
    }
    assert_eq!(texts, expected, "every page carries a message whole");
    assert!(
        pages > 1,
        "740 KiB of queue does not arrive in one response"
    );
    client.close().await;
    daemon.stop().await;
}

/// Every page of a thread's replay over the paired transport: its events, how
/// many pages and frame bytes it took, and the cursor it ended on.
async fn replay(
    client: &mut SecureClient,
    thread_id: &rein_protocol::ThreadId,
    skip_summaries: bool,
) -> (Vec<rein_protocol::SeqEvent>, usize, usize, u64) {
    let mut since = 0;
    let mut events = Vec::new();
    let (mut pages, mut bytes) = (0, 0);
    loop {
        let (frames, result) = client
            .request_frames(ClientRequest::GetThread {
                thread_id: thread_id.clone(),
                since_seq: since,
                skip_summaries,
                tail_turns: None,
                before_seq: None,
            })
            .await;
        pages += 1;
        bytes += frames.iter().map(String::len).sum::<usize>();
        match result {
            Ok(ResponseBody::Thread {
                events: page,
                next_seq,
                more,
                ..
            }) => {
                assert!(next_seq >= since, "the cursor never goes back");
                events.extend(page);
                since = next_seq;
                if !more {
                    return (events, pages, bytes, since);
                }
            }
            other => panic!("unexpected GetThread answer: {other:?}"),
        }
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_large_prompt_fits_the_paired_frames_and_is_replayed_whole() {
    // The paired transport refuses a frame over 512 KiB. A long prompt must
    // still be accepted, journaled once and replayed in pages whose chunks
    // each fit one frame, with its text unchanged.
    let client_identity = device_identity();
    let allowed = PairingPolicy::new([client_identity.public().noise_public]);
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(allowed),
    ));
    let daemon = boot(Arc::clone(&service)).await;
    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    client.hello().await;
    let host = match client
        .request(ClientRequest::ListHosts)
        .await
        .expect("hosts")
    {
        ResponseBody::Hosts { hosts } => hosts[0].host_id.clone(),
        other => panic!("unexpected host response: {other:?}"),
    };
    let thread_id = match client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: "/tmp/rein-secure-workspace".into(),
            model: "fake-model".into(),
            prompt: "start".into(),
            attachments: Vec::new(),
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread")
    {
        ResponseBody::ThreadCreated { thread_id, .. } => thread_id,
        other => panic!("unexpected CreateThread response: {other:?}"),
    };

    let large = "L".repeat(600 * 1024);
    let mut prompts = vec![large.clone()];
    for filler in ["m", "n", "o"] {
        prompts.push(filler.repeat(100 * 1024));
    }
    for text in &prompts {
        let accepted = client
            .request(ClientRequest::SendMessage {
                thread_id: thread_id.clone(),
                text: text.clone(),
                attachments: Vec::new(),
                steer: false,
                turn_id: None,
                client_message_id: None,
            })
            .await;
        assert!(
            matches!(accepted, Ok(ResponseBody::MessageAccepted { .. })),
            "the paired path accepts a long message: {accepted:?}"
        );
    }

    // A message sent while a turn runs is queued and becomes its own transcript
    // row when it is promoted. Wait until every prompt has a row, paging the way
    // the replay below does, so what follows tests the transport rather than how
    // quickly the fake finished its turns.
    let deadline = std::time::Instant::now() + SECURE_WAIT;
    loop {
        let mut since = 0;
        let mut seen = 0;
        loop {
            let (_, result) = client
                .request_frames(ClientRequest::GetThread {
                    thread_id: thread_id.clone(),
                    since_seq: since,
                    skip_summaries: false,
                    tail_turns: None,
                    before_seq: None,
                })
                .await;
            match result {
                Ok(ResponseBody::Thread {
                    events,
                    next_seq,
                    more,
                    ..
                }) => {
                    seen += events
                        .into_iter()
                        .filter(|entry| {
                            matches!(
                                &entry.event,
                                Event::ItemCompleted {
                                    item: rein_protocol::Item::Message {
                                        role: MessageRole::User,
                                        ..
                                    },
                                    ..
                                }
                            )
                        })
                        .count();
                    since = next_seq;
                    if !more {
                        break;
                    }
                }
                other => panic!("unexpected GetThread answer: {other:?}"),
            }
        }
        if seen >= prompts.len() || std::time::Instant::now() >= deadline {
            break;
        }
        tokio::time::sleep(std::time::Duration::from_millis(25)).await;
    }

    let mut since = 0;
    let mut texts = Vec::new();
    let mut saw_more = false;
    loop {
        let (frames, result) = client
            .request_frames(ClientRequest::GetThread {
                thread_id: thread_id.clone(),
                since_seq: since,
                skip_summaries: false,
                tail_turns: None,
                before_seq: None,
            })
            .await;
        for frame in &frames {
            assert!(
                frame.len() <= rein_transport::DEFAULT_MAX_FRAME_BYTES,
                "a replayed frame is {} bytes, over the transport limit",
                frame.len()
            );
        }
        match result {
            Ok(ResponseBody::Thread {
                events,
                next_seq,
                more,
                ..
            }) => {
                for entry in events {
                    if let Event::ItemCompleted {
                        item:
                            rein_protocol::Item::Message {
                                role: MessageRole::User,
                                text,
                                ..
                            },
                        ..
                    } = entry.event
                    {
                        texts.push(text);
                    }
                }
                since = next_seq;
                saw_more |= more;
                if !more {
                    break;
                }
            }
            other => panic!("unexpected GetThread answer: {other:?}"),
        }
    }
    assert!(saw_more, "the replay was paged");
    assert_eq!(
        texts.iter().filter(|text| **text == large).count(),
        1,
        "the long prompt is journaled once and replayed whole"
    );
    for text in prompts.iter().skip(1) {
        assert!(
            texts.iter().any(|candidate| candidate == text),
            "every accepted prompt is replayed whole"
        );
    }

    // The same replay without whole summaries (ADR-101): the same transcript,
    // no `thread_upserted`, in no more pages and fewer bytes.
    let (full, full_pages, full_bytes, full_end) = replay(&mut client, &thread_id, false).await;
    let (lean, lean_pages, lean_bytes, lean_end) = replay(&mut client, &thread_id, true).await;
    assert!(
        full.iter()
            .any(|entry| matches!(entry.event, Event::ThreadUpserted(_))),
        "the ordinary replay carries summaries"
    );
    assert!(
        !lean
            .iter()
            .any(|entry| matches!(entry.event, Event::ThreadUpserted(_))),
        "the lean replay leaves every summary out"
    );
    let transcript: Vec<_> = full
        .iter()
        .filter(|entry| !matches!(entry.event, Event::ThreadUpserted(_)))
        .cloned()
        .collect();
    assert_eq!(lean, transcript, "the same transcript, in order");
    assert_eq!(lean_end, full_end, "the cursor ends at the same place");
    assert!(
        lean_pages <= full_pages,
        "{lean_pages} vs {full_pages} pages"
    );
    assert!(
        lean_bytes < full_bytes,
        "{lean_bytes} vs {full_bytes} bytes"
    );
    client.close().await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn legacy_rows_replay_whole_and_in_order_over_the_paired_transport() {
    // Rows written before `at` existed re-serialize with `"at":null`, so a
    // page budgeted by stored bytes can carry more text than the budget says.
    // The paired transport must still deliver every event whole, in order,
    // with each frame under its limit: an oversized event travels in chunks.
    let client_identity = device_identity();
    let allowed = PairingPolicy::new([client_identity.public().noise_public]);
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(allowed),
    ));
    let daemon = boot(Arc::clone(&service)).await;
    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    client.hello().await;
    let host = match client
        .request(ClientRequest::ListHosts)
        .await
        .expect("hosts")
    {
        ResponseBody::Hosts { hosts } => hosts[0].host_id.clone(),
        other => panic!("unexpected host response: {other:?}"),
    };
    let thread_id = match client
        .request(ClientRequest::CreateThread {
            host,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: daemon.workspace.display().to_string(),
            model: "fake-model".into(),
            prompt: "start".into(),
            attachments: Vec::new(),
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            worktree: None,
            start_from_origin: false,
            chat: false,
            start_id: None,
            group: None,
        })
        .await
        .expect("create thread")
    {
        ResponseBody::ThreadCreated { thread_id, .. } => thread_id,
        other => panic!("unexpected CreateThread response: {other:?}"),
    };

    // The daemon keeps its journal in the test's data directory; a second
    // connection writes rows the way an older daemon left them.
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(daemon.workspace.join("events.db"))
                .create_if_missing(true),
        )
        .await
        .expect("journal connection");
    let cursor: i64 = sqlx::query_scalar(
        "SELECT COALESCE(MAX(seq), 0) FROM daemon_wire_events WHERE thread_id = ?",
    )
    .bind(thread_id.as_str())
    .fetch_one(&pool)
    .await
    .expect("last seq");

    // One event larger than the transport's 512 KiB frame limit, alone in its
    // stored-byte page, then two small ones that follow it.
    let huge = "l".repeat(700 * 1024);
    let legacy = |index: usize, text: &str| {
        serde_json::json!({
            "type": "item_completed",
            "thread_id": thread_id.as_str(),
            "turn_id": "turn_legacy",
            "item": {
                "kind": "message",
                "item_id": format!("legacy-{index}"),
                "role": "user",
                "text": text,
                "attachments": [],
            },
        })
        .to_string()
    };
    let mut expected = Vec::new();
    for (index, text) in [(0, huge.as_str()), (1, "small one"), (2, "small two")] {
        let seq: i64 = sqlx::query_scalar(
            "INSERT INTO daemon_wire_events (thread_id, event_json, recorded_at)
             VALUES (?, ?, '2026-11-20T10:00:00Z') RETURNING seq",
        )
        .bind(thread_id.as_str())
        .bind(legacy(index, text))
        .fetch_one(&pool)
        .await
        .expect("legacy row");
        expected.push((seq as u64, format!("legacy-{index}"), text.len()));
    }

    let last_legacy = expected.last().expect("legacy rows").0;
    let mut since = cursor as u64;
    let mut seen = Vec::new();
    let mut chunked_pages = 0;
    loop {
        let (frames, result) = client
            .request_frames(ClientRequest::GetThread {
                thread_id: thread_id.clone(),
                since_seq: since,
                skip_summaries: false,
                tail_turns: None,
                before_seq: None,
            })
            .await;
        for frame in &frames {
            assert!(
                frame.len() <= rein_transport::DEFAULT_MAX_FRAME_BYTES,
                "a replayed frame is {} bytes, over the transport limit",
                frame.len()
            );
        }
        if frames.len() > 1 {
            chunked_pages += 1;
        }
        match result {
            Ok(ResponseBody::Thread {
                events,
                next_seq,
                more,
                ..
            }) => {
                for entry in events {
                    // The thread's own turn may still write live events; only
                    // the rows this test wrote are being checked.
                    if !expected.iter().any(|(seq, _, _)| *seq == entry.seq) {
                        continue;
                    }
                    let Event::ItemCompleted {
                        item: rein_protocol::Item::Message { item_id, text, .. },
                        ..
                    } = entry.event
                    else {
                        panic!("unexpected replayed legacy event: {:?}", entry.event);
                    };
                    seen.push((entry.seq, item_id, text.len()));
                }
                since = next_seq;
                if !more || since >= last_legacy {
                    break;
                }
            }
            other => panic!("unexpected GetThread answer: {other:?}"),
        }
    }
    assert!(
        chunked_pages > 0,
        "the oversized legacy event needed outbound chunks"
    );
    assert_eq!(
        seen, expected,
        "every legacy event arrives whole, exactly once, in order"
    );
    client.close().await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn a_quiet_session_keeps_its_path_on_probes_alone() {
    // The daemon closes a path that carries no authenticated packet for its
    // `path_timeout`. A health probe is an authenticated control record, so an
    // idle session that keeps probing must keep its path; counting only data
    // closed every session that paused for a moment.
    let client_identity = device_identity();
    let mut options = SecureOptions::new(device_identity())
        .with_policy(PairingPolicy::new([client_identity.public().noise_public]));
    options.path_timeout = Duration::from_secs(1);
    // Deliberately not the test helper: this test is about the daemon's own
    // path deadline, so it must keep the short one.
    let service = Arc::new(SecureService::new(options));
    let daemon = boot(Arc::clone(&service)).await;
    // Pinged after 250 ms of silence, so a loaded machine has 750 ms of
    // scheduling slack under the daemon's 1 s cut: this test is about the
    // daemon counting probes, not about the client's cadence.
    let mut client =
        SecureClient::connect_probing(&daemon, client_identity, None, [11u8; SESSION_ID_LEN], 240)
            .await;
    client.hello().await;

    // Three times the daemon's deadline with nothing to say: the client's own
    // probes are the only traffic on the path.
    tokio::time::sleep(Duration::from_secs(3)).await;

    client.hello().await;
    assert_eq!(
        service.session_count(),
        1,
        "a quiet session with live probes must keep its path"
    );
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn secure_transport_rejects_a_revoked_device() {
    let client_identity = device_identity();
    let client_key = client_identity.public().noise_public;
    let allowed = PairingPolicy::new([client_key]);
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(allowed),
    ));
    service.revoke(client_key);
    let daemon = boot(Arc::clone(&service)).await;

    let mut engine = EngineConfig::new(
        [12u8; SESSION_ID_LEN],
        client_identity,
        service.public_identity().noise_public,
    );
    engine.psk = None;
    let paths = vec![ClientPath::websocket(
        TransportPathKind::Direct,
        format!("ws://{}/secure", daemon.addr),
    )];
    let mut client = Client::connect(ClientConfig::new(engine, paths)).expect("start client");

    let outcome = tokio::time::timeout(SECURE_WAIT, async {
        loop {
            match client.recv().await {
                Some(ClientEvent::Closed { reason }) => return reason,
                Some(ClientEvent::Established(_)) => panic!("revoked device was admitted"),
                Some(_) => {}
                None => panic!("client stopped without a reason"),
            }
        }
    })
    .await
    .expect("timed out waiting for the rejection");
    assert!(
        outcome.contains("revoked") || outcome.contains("not paired"),
        "unexpected rejection reason: {outcome}"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn a_resumed_path_reattaches_without_forking_the_session() {
    let client_identity = device_identity();
    let allowed = PairingPolicy::new([client_identity.public().noise_public]);
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(allowed),
    ));
    let daemon = boot(Arc::clone(&service)).await;

    // A first socket establishes the logical session and its application loop.
    let mut first = SecureClient::connect(&daemon, client_identity.clone(), None).await;
    first.hello().await;
    let ticket = first.ticket.expect("the daemon issues a resume ticket");
    assert_eq!(service.session_count(), 1);

    // The path drops (a dead LAN socket, a relay reconnect). The daemon keeps
    // the logical session and its application loop alive for the resume grace.
    first.close().await;
    for _ in 0..500 {
        if service.session_count() == 1 {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert_eq!(
        service.session_count(),
        1,
        "losing a path must not destroy the logical session"
    );

    // A new socket presents the same session id and resume token. It must
    // attach to the existing session rather than start a second application
    // loop, which would fork the outbound stream.
    let mut engine = EngineConfig::new(
        ticket.session_id,
        client_identity,
        service.public_identity().noise_public,
    );
    engine.resume = Some(ticket);
    let paths = vec![ClientPath::websocket(
        TransportPathKind::Tailscale,
        format!("ws://{}/secure", daemon.addr),
    )];
    let mut resumed =
        Client::connect(ClientConfig::new(engine, paths)).expect("start second client");
    let mut resumed_ticket = None;
    tokio::time::timeout(SECURE_WAIT, async {
        loop {
            match resumed.recv().await {
                Some(ClientEvent::Established(value)) => {
                    resumed_ticket = Some(value);
                    return;
                }
                Some(ClientEvent::Closed { reason }) => {
                    panic!("the resumed path was rejected: {reason}")
                }
                Some(_) => {}
                None => panic!("the second client stopped before resuming"),
            }
        }
    })
    .await
    .expect("timed out waiting for the resume");
    assert_eq!(
        service.session_count(),
        1,
        "a resumed path must not fork the logical session"
    );

    // The pre-existing application loop is still the one handling requests.
    let mut resumed = SecureClient {
        client: resumed,
        next_id: 1,
        pending: VecDeque::new(),
        ticket: resumed_ticket,
        chunk: None,
    };
    resumed.hello().await;
    resumed.close().await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn an_idle_session_resumes_after_its_path_detaches() {
    // A device that only probes is alive. Its path can still drop (the LAN
    // goes away, the relay socket reconnects), so the resume grace must count
    // from its last authenticated record. Counting only application frames
    // evicted a long-idle device before its token was even looked up.
    let client_identity = device_identity();
    let allowed = PairingPolicy::new([client_identity.public().noise_public]);
    let mut options = SecureOptions::new(device_identity()).with_policy(allowed);
    // The grace is four path timeouts (eight seconds here). Idle well past it
    // on probes alone, so without the fix the session's last_seen_ms is stale
    // by the detach, while the resume itself still has the whole grace.
    options.path_timeout = Duration::from_secs(2);
    let service = Arc::new(SecureService::new(options));
    let daemon = boot(Arc::clone(&service)).await;

    let client = SecureClient::connect(&daemon, client_identity.clone(), None).await;
    let ticket = client.ticket.expect("the daemon issues a resume ticket");
    // Twelve seconds is 1.5x the eight-second grace; the client's 250 ms
    // probes are the only traffic and keep the path open the whole time.
    tokio::time::sleep(Duration::from_secs(12)).await;
    assert_eq!(
        service.session_count(),
        1,
        "probes must keep the idle session"
    );
    assert_eq!(
        service.attached_path_count(&ticket.session_id),
        Some(1),
        "the idle session still has its path"
    );

    client.close().await;
    // Wait until the daemon has seen the socket close. Resuming while the old
    // path is still attached would keep the session for the wrong reason.
    tokio::time::timeout(Duration::from_secs(10), async {
        while service.attached_path_count(&ticket.session_id) != Some(0) {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the daemon detaches a closed path");

    // A new socket presents the same session id and token, the way a device
    // that lost its LAN path resumes over the relay.
    let mut engine = EngineConfig::new(
        ticket.session_id,
        client_identity,
        service.public_identity().noise_public,
    );
    engine.resume = Some(ticket);
    // The client's own path deadline stays out of reach, as in the other
    // tests here; the daemon's short deadline is what this test exercises.
    engine.path_timeout_ms = 60_000;
    let paths = vec![ClientPath::websocket(
        TransportPathKind::Relay,
        format!("ws://{}/secure", daemon.addr),
    )];
    let mut resumed = Client::connect(ClientConfig::new(engine, paths)).expect("start resume");
    let mut resumed_ticket = None;
    tokio::time::timeout(SECURE_WAIT, async {
        loop {
            match resumed.recv().await {
                Some(ClientEvent::Established(value)) => {
                    resumed_ticket = Some(value);
                    return;
                }
                Some(ClientEvent::Closed { reason }) => {
                    panic!("an idle session was refused on resume: {reason}")
                }
                Some(_) => {}
                None => panic!("the resume client stopped before establishing"),
            }
        }
    })
    .await
    .expect("the idle session resumes within its grace");

    // The resume attached to the existing session, and it still answers.
    // On 1-RTT resume the daemon attaches as soon as the initiator's first
    // encrypted record (`Ack` proof-of-liveness) arrives over loopback
    // (ADR-178), so wait briefly for that packet to land.
    assert_eq!(
        service.session_count(),
        1,
        "the resume must not start a second session"
    );
    tokio::time::timeout(Duration::from_secs(2), async {
        while service.attached_path_count(&ticket.session_id) != Some(1) {
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    })
    .await
    .expect("the resumed path attaches once its proof-of-liveness record arrives");
    assert_eq!(service.attached_path_count(&ticket.session_id), Some(1));
    let mut resumed = SecureClient {
        client: resumed,
        next_id: 1,
        pending: VecDeque::new(),
        ticket: resumed_ticket,
        chunk: None,
    };
    resumed.hello().await;
    resumed.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn secure_transport_psk_pairs_a_new_device() {
    let client_identity = device_identity();
    let daemon_identity = device_identity();
    let psk = [0x5au8; TOKEN_LEN];
    let service = Arc::new(secure(SecureOptions::new(daemon_identity).with_psk(psk)));
    let daemon = boot(Arc::clone(&service)).await;

    let mut client = SecureClient::connect(&daemon, client_identity.clone(), Some(psk)).await;
    client.hello().await;
    assert!(
        service.is_allowed(&client_identity.public().noise_public),
        "PSK pairing must add the device to the allowlist"
    );
    assert_eq!(
        service.psk(),
        None,
        "a completed pairing must consume the one-time secret"
    );
    client.close().await;
    daemon.stop().await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn a_slow_durable_pairing_write_does_not_fail_the_pairing() {
    // The daemon records a pairing durably (registry write, pairing-file
    // delete) between the handshake and `Welcome`. On a slow or loaded disk
    // that can take longer than the client's 1 s established-path liveness
    // limit; a legitimate pairing must still complete.
    let psk = [0x5cu8; TOKEN_LEN];
    let service = Arc::new(secure(SecureOptions::new(device_identity()).with_psk(psk)));
    let daemon = boot(Arc::clone(&service)).await;
    let registry = Arc::clone(&daemon.devices);
    service.set_pairing_hook(Arc::new(move |key| {
        std::thread::sleep(Duration::from_millis(1_300));
        registry
            .complete_direct(key)
            .map_err(|error| error.to_string())
    }));
    let phone = device_identity();
    let mut client = SecureClient::connect(&daemon, phone.clone(), Some(psk)).await;
    client.hello().await;
    assert!(service.is_allowed(&phone.public().noise_public));
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn an_allowlisted_device_connects_plainly_while_a_psk_is_armed() {
    // M1: the daemon used to pick `IKpsk2` for every handshake while a secret
    // was armed, so an already-paired device that correctly speaks plain `IK`
    // failed with `decrypt error`. The pattern must be chosen per device.
    let client_identity = device_identity();
    let client_key = client_identity.public().noise_public;
    let psk = [0x7au8; TOKEN_LEN];
    let service = Arc::new(secure(
        SecureOptions::new(device_identity())
            .with_policy(PairingPolicy::new([client_key]))
            .with_psk(psk),
    ));
    let daemon = boot(Arc::clone(&service)).await;
    assert_eq!(service.psk(), Some(psk), "the secret must start armed");

    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    client.hello().await;
    assert!(
        service.is_allowed(&client_key),
        "the paired device must stay admitted"
    );
    assert_eq!(
        service.psk(),
        Some(psk),
        "a paired device's handshake must not consume the pairing secret"
    );
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_watcher_armed_psk_does_not_lock_out_an_allowlisted_device() {
    // M1, watcher path: `reind pair --direct` arms the secret with `set_psk`
    // rather than `with_psk`, and the same per-device choice must apply.
    let client_identity = device_identity();
    let client_key = client_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([client_key])),
    ));
    let daemon = boot(Arc::clone(&service)).await;
    let psk = [0x7bu8; TOKEN_LEN];
    write_pairing(
        daemon.dir.as_ref().unwrap().path(),
        psk,
        120,
        vec![PairScope::View],
    );
    wait_for_secret(&service, psk).await;

    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    client.hello().await;
    assert_eq!(
        service.psk(),
        Some(psk),
        "the watcher-armed secret must stay armed after a paired device connects"
    );
    assert!(service.is_allowed(&client_key));
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_fresh_device_without_the_psk_is_refused_while_one_is_armed() {
    // M1(c): arming a secret must not turn `NotPaired` into admission for a
    // device that cannot prove possession of it.
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_psk([0x7cu8; TOKEN_LEN]),
    ));
    let daemon = boot(Arc::clone(&service)).await;
    let identity = device_identity();
    expect_refused_without_secret(&daemon, identity).await;
    assert_eq!(
        service.psk(),
        Some([0x7cu8; TOKEN_LEN]),
        "a refused device must not consume the secret"
    );
    daemon.stop().await;
}

fn create_thread_request(host: rein_protocol::HostId) -> ClientRequest {
    create_thread_in(host, "/tmp/rein-secure-workspace")
}

fn create_thread_in(host: rein_protocol::HostId, workspace: &str) -> ClientRequest {
    ClientRequest::CreateThread {
        host,
        harness: HarnessKind::ClaudeCode,
        agent_id: None,
        workspace_path: workspace.into(),
        model: "fake-model".into(),
        prompt: "scope test".into(),
        attachments: Vec::new(),
        runtime_mode: RuntimeMode::ApprovalRequired,
        reasoning_effort: None,
        fast: false,
        worktree: None,
        start_from_origin: false,
        chat: false,
        start_id: None,
        group: None,
    }
}

async fn host_of(client: &mut SecureClient) -> rein_protocol::HostId {
    match client
        .request(ClientRequest::ListHosts)
        .await
        .expect("hosts")
    {
        ResponseBody::Hosts { hosts } => hosts[0].host_id.clone(),
        other => panic!("unexpected host response: {other:?}"),
    }
}

impl SecureClient {
    async fn hello_result(&mut self) -> Result<ResponseBody, ProtoError> {
        self.request(ClientRequest::Hello {
            protocol_version: rein_protocol::PROTOCOL_VERSION,
            device: DeviceInfo {
                device_id: DeviceId::new("dev_secure"),
                name: "secure integration test".into(),
                platform: "linux".into(),
                app_version: "0.1.0".into(),
            },
        })
        .await
    }

    async fn send_pty_input(&mut self, stream_id: u32, data: &[u8]) {
        let frame = rein_protocol::BinaryFrame {
            kind: rein_protocol::BinaryKind::PtyInput,
            stream_id,
            seq: 0,
            payload: data.to_vec(),
        };
        self.client
            .send(rein_transport::AppFrame::binary(frame.encode()))
            .await
            .expect("send binary frame");
    }

    /// The next error event the daemon pushes (it answers refused binary frames
    /// with one, because they carry no request id).
    async fn next_error_event(&mut self) -> String {
        loop {
            if let Some(index) = self
                .pending
                .iter()
                .position(|(_, event)| matches!(event, Event::Error { .. }))
            {
                if let Some((_, Event::Error { message, .. })) = self.pending.remove(index) {
                    return message;
                }
            }
            if let ServerFrame::Event { seq, event } = self.read_frame().await {
                self.pending.push_back((seq, event));
            }
        }
    }
}

#[tokio::test]
async fn a_transport_key_without_a_registry_entry_is_refused() {
    // A key can complete the Noise handshake (it is on the transport
    // allowlist) and still have no recorded authorisation. That used to grant
    // unrestricted access; it must be denied.
    let client_identity = device_identity();
    let service = Arc::new(secure(
        SecureOptions::new(device_identity())
            .with_policy(PairingPolicy::new([client_identity.public().noise_public])),
    ));
    let daemon = boot_with(Arc::clone(&service), Arc::new(DeviceRegistry::in_memory())).await;
    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    let denied = client.hello_result().await.expect_err("must be denied");
    assert_eq!(denied.code, rein_protocol::ProtoErrorCode::Forbidden);
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_peer_daemon_key_cannot_issue_client_requests_on_secure() {
    // A peer daemon key is admitted by the transport (it must be, to reach
    // `/secure-mcp`) and is registered as a host with no client scopes. On the
    // client route it may not do anything: not even Hello.
    let peer_identity = device_identity();
    let key = peer_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .register_host(
            rein_protocol::HostId::new("host_peer"),
            key,
            Some("dev_peer".into()),
        )
        .expect("persist");
    assert_eq!(devices.scopes_for_key(&key), None);
    let daemon = boot_with(Arc::clone(&service), devices).await;
    let mut client = SecureClient::connect(&daemon, peer_identity, None).await;
    let id = client.next_id;
    let text = serde_json::to_string(&ClientFrame {
        id,
        body: ClientRequest::ListHosts,
    })
    .expect("serialise frame");
    // The daemon may already have closed the session; a refused send is a
    // refusal, not a test failure.
    let sent = client
        .client
        .send(rein_transport::AppFrame::text(text))
        .await
        .is_ok();
    let outcome = tokio::time::timeout(SECURE_WAIT, async {
        if !sent {
            return None;
        }
        loop {
            match client.client.recv().await {
                Some(ClientEvent::Frame(frame)) => {
                    if let Ok(ServerFrame::Response {
                        id: response_id,
                        result,
                    }) = serde_json::from_str(frame.as_text().unwrap_or_default())
                        && response_id == id
                    {
                        return Some(result);
                    }
                }
                Some(ClientEvent::Closed { .. }) | None => return None,
                Some(_) => {}
            }
        }
    })
    .await
    .expect("the daemon must refuse promptly");
    match outcome {
        None => {}
        Some(Err(denied)) => assert_eq!(denied.code, rein_protocol::ProtoErrorCode::Forbidden),
        Some(Ok(body)) => panic!("a peer daemon key issued a client request: {body:?}"),
    }
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_relay_claim_cannot_replace_the_authenticated_key() {
    // The viewer's key is registered view-only; whatever device id a relay
    // might attach, the daemon resolves the identity from the key.
    let client_identity = device_identity();
    let key = client_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("viewer", key, vec![PairScope::View])
        .expect("persist");
    devices
        .insert_scoped("admin", [0x77u8; 32], PairScope::ALL.to_vec())
        .expect("persist");
    let daemon = boot_with(Arc::clone(&service), devices).await;
    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    client.hello().await;
    let host = host_of(&mut client).await;
    let denied = client
        .request(create_thread_request(host))
        .await
        .expect_err("view-only may not create threads");
    assert_eq!(denied.code, rein_protocol::ProtoErrorCode::Forbidden);
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_view_only_device_cannot_type_into_a_terminal() {
    let client_identity = device_identity();
    let key = client_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("viewer", key, vec![PairScope::View])
        .expect("persist");
    let daemon = boot_with(Arc::clone(&service), devices).await;
    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    client.hello().await;
    // Stream ids are sequential; this device did not open or attach anything.
    client.send_pty_input(1, b"touch pwned\n").await;
    let message = client.next_error_event().await;
    assert!(message.contains("terminal"), "{message}");
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_pending_device_is_admitted_only_after_the_host_confirms() {
    // Regression for E4: the relay announces the key, the host compares the
    // SAS, and only an admin-scoped ConfirmPairing admits it.
    let phone_identity = device_identity();
    let phone_key = phone_identity.public().noise_public;
    let admin_identity = device_identity();
    let admin_key = admin_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([admin_key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("dev_admin", admin_key, PairScope::ALL.to_vec())
        .expect("persist");
    let daemon_key = service.public_identity().noise_public;
    let old_identity = device_identity();
    let old = old_identity.public().noise_public;
    let announce = |key| {
        devices
            .provision_scoped("dev_phone", key, vec![PairScope::View])
            .expect("persist");
        devices.note_confirmation("dev_phone", "Phone", &key, &daemon_key);
    };
    announce(old);
    let daemon = boot_with(Arc::clone(&service), Arc::clone(&devices)).await;

    expect_rejected(&daemon, old_identity, [0u8; TOKEN_LEN]).await;
    assert!(!service.is_allowed(&old), "a pending key was admitted");

    let mut admin = SecureClient::connect(&daemon, admin_identity, None).await;
    admin.hello().await;
    let decide = |confirm, confirmation_id| ClientRequest::ConfirmPairing {
        device_id: DeviceId::new("dev_phone"),
        confirm,
        confirmation_id,
    };
    let refused = admin.request(decide(true, None)).await.unwrap_err();
    assert_eq!(refused.code, rein_protocol::ProtoErrorCode::Conflict);
    let ResponseBody::PairingConfirmations { confirmations } = admin
        .request(ClientRequest::PairingConfirmations)
        .await
        .unwrap()
    else {
        panic!("missing confirmations")
    };
    let shown = confirmations[0].confirmation_id.clone().unwrap();
    announce(phone_key);
    devices.note_confirmation("dev_phone", "Late", &old, &daemon_key);
    for decision in [
        decide(true, None),
        decide(true, Some(shown.clone())),
        decide(false, Some(shown.clone())),
    ] {
        let refused = admin.request(decision).await.unwrap_err();
        assert_eq!(refused.code, rein_protocol::ProtoErrorCode::Conflict);
        assert!(devices.is_pending(&phone_key));
        assert!(!service.is_allowed(&phone_key));
    }
    let ResponseBody::PairingConfirmations { confirmations } = admin
        .request(ClientRequest::PairingConfirmations)
        .await
        .unwrap()
    else {
        panic!("missing replacement")
    };
    assert_ne!(confirmations[0].confirmation_id.as_ref(), Some(&shown));
    // An explicit stale id still wins over the newly read card.
    let refused = admin.request(decide(true, Some(shown))).await.unwrap_err();
    assert_eq!(refused.code, rein_protocol::ProtoErrorCode::Conflict);
    // The replacement poll may still be on its way to an older app.
    // Further polls of the same replacement must not clear that ambiguity.
    admin
        .request(ClientRequest::PairingConfirmations)
        .await
        .unwrap();
    for confirm in [true, false] {
        let refused = admin.request(decide(confirm, None)).await.unwrap_err();
        assert_eq!(refused.code, rein_protocol::ProtoErrorCode::Conflict);
        assert!(devices.is_pending(&phone_key));
        assert!(!service.is_allowed(&phone_key));
    }
    match admin
        .request(decide(true, confirmations[0].confirmation_id.clone()))
        .await
        .expect("confirm the pairing")
    {
        ResponseBody::Ack => {}
        other => panic!("unexpected confirm response: {other:?}"),
    }
    assert!(service.is_allowed(&phone_key));
    assert_eq!(
        devices.scopes_for_key(&phone_key),
        Some(vec![PairScope::View])
    );
    admin.close().await;

    // A fresh logical session: the admin's session id must not be reused while
    // its close is still settling.
    let mut phone =
        SecureClient::connect_with_session(&daemon, phone_identity, None, [0x31u8; SESSION_ID_LEN])
            .await;
    phone.hello().await;
    phone.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_view_only_device_cannot_confirm_a_pending_pairing() {
    // E4: confirming is an admin decision. A view-only device must not be able
    // to admit a key the host has not compared, and the entry stays pending.
    let phone_key = device_identity().public().noise_public;
    let viewer_identity = device_identity();
    let viewer_key = viewer_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([viewer_key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("dev_viewer", viewer_key, vec![PairScope::View])
        .expect("persist");
    devices
        .provision_scoped("dev_phone", phone_key, vec![PairScope::View])
        .expect("persist");
    let daemon = boot_with(Arc::clone(&service), Arc::clone(&devices)).await;

    let mut viewer = SecureClient::connect(&daemon, viewer_identity, None).await;
    viewer.hello().await;
    let refused = viewer
        .request(ClientRequest::ConfirmPairing {
            device_id: DeviceId::new("dev_phone"),
            confirm: true,
            confirmation_id: None,
        })
        .await
        .expect_err("a view-only device must not confirm a pairing");
    assert_eq!(refused.code, rein_protocol::ProtoErrorCode::Forbidden);
    assert!(
        devices.is_pending(&phone_key),
        "a refused decision must not change the pending entry"
    );
    assert!(!service.is_allowed(&phone_key));
    viewer.close().await;
    daemon.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn large_terminal_snapshot_keeps_the_secure_socket_open() {
    let identity = device_identity();
    let policy = PairingPolicy::new([identity.public().noise_public]);
    let daemon = boot(Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(policy),
    )))
    .await;
    let mut client = SecureClient::connect(&daemon, identity, None).await;
    client.hello().await;
    let host = host_of(&mut client).await;
    let ResponseBody::TerminalOpened { terminal } = client
        .request(ClientRequest::TerminalOpen {
            thread_id: None,
            host: host.clone(),
            cwd: daemon.workspace.to_string_lossy().into_owned(),
            shell: Some("/bin/sh".into()),
            args: vec![
                "-c".into(),
                r#"awk 'BEGIN { for (i=1;i<=6000;i++) printf "line %d %0130d\n", i, i }'"#.into(),
            ],
            cols: 160,
            rows: 24,
        })
        .await
        .unwrap()
    else {
        panic!("expected terminal")
    };
    tokio::time::timeout(SECURE_WAIT, async {
        loop {
            let ResponseBody::Terminals { terminals } = client
                .request(ClientRequest::TerminalList { thread_id: None })
                .await
                .unwrap()
            else {
                panic!("expected list")
            };
            if terminals
                .iter()
                .any(|t| t.terminal_id == terminal.terminal_id && t.exit.is_some())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
    })
    .await
    .expect("terminal exited");

    // Scrollback is bounded by memory (ADR-197): at 160 columns the terminal
    // keeps fewer than the 6,000 lines printed, so the oldest ones are gone.
    // The screen's last row is the empty line after the final newline.
    let kept = rein_vt::scrollback_lines(160) + 24;
    assert!(
        kept < 6_000,
        "the test must print more than the terminal keeps"
    );
    let oldest_kept = 6_000 + 2 - kept;
    let near_oldest = format!("line {} ", oldest_kept + 10);
    let trimmed = format!("line {} ", oldest_kept - 10);
    for snapshot_parts in [None, Some(true)] {
        let ResponseBody::TerminalAttached {
            snapshot,
            start_seq,
            snapshot_follows,
            ..
        } = client
            .request(ClientRequest::TerminalAttach {
                terminal_id: terminal.terminal_id.clone(),
                cols: Some(160),
                rows: Some(24),
                reply_positions_v2: true,
                snapshot_parts,
            })
            .await
            .unwrap()
        else {
            panic!("expected attach")
        };
        assert_eq!(snapshot_follows, snapshot_parts.unwrap_or(false));
        assert!(start_seq > 0);
        if snapshot_parts.is_none() {
            // An older client still gets the whole history inline: the reply
            // is JSON text, which the daemon splits into frames that fit.
            assert!(snapshot.len() > rein_transport::DEFAULT_MAX_FRAME_BYTES);
            assert!(snapshot.contains(&near_oldest) && snapshot.contains("line 6000 "));
            assert!(
                !snapshot.contains(&trimmed),
                "lines past the bound are trimmed"
            );
        } else {
            assert!(snapshot.is_empty());
            let mut joined = Vec::new();
            loop {
                let SecureFrame::Binary(bytes) = client.next_any().await else {
                    continue;
                };
                assert!(bytes.len() <= rein_transport::DEFAULT_MAX_FRAME_BYTES);
                let frame = BinaryFrame::decode(&bytes).unwrap();
                assert_eq!(frame.kind, BinaryKind::PtySnapshotPart);
                assert_eq!(frame.seq, start_seq);
                assert_eq!(frame.stream_id, terminal.stream_id);
                assert_eq!(frame.payload[..4], (joined.len() as u32).to_le_bytes());
                let total = u32::from_le_bytes(frame.payload[4..8].try_into().unwrap()) as usize;
                joined.extend_from_slice(&frame.payload[8..]);
                if joined.len() == total {
                    break;
                }
            }
            assert!(joined.len() > rein_transport::DEFAULT_MAX_FRAME_BYTES);
            let ansi = String::from_utf8(joined).unwrap();
            assert!(ansi.contains(&near_oldest) && ansi.contains("line 6000 "));
            assert!(!ansi.contains(&trimmed), "lines past the bound are trimmed");
        }
        assert_eq!(host_of(&mut client).await, host);
    }
    client.close().await;
    daemon.stop().await;
}

/// A viewer that stops acking a busy terminal falls out of the output ring;
/// the snapshot that catches it up must fit one paired frame, or the whole
/// session drops (ADR-192). An older client gets the capped snapshot.
#[cfg(unix)]
#[tokio::test]
async fn a_stalled_viewer_on_a_busy_terminal_resyncs_without_dropping_the_secure_socket() {
    let identity = device_identity();
    let policy = PairingPolicy::new([identity.public().noise_public]);
    let daemon = boot(Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(policy),
    )))
    .await;
    let mut client = SecureClient::connect(&daemon, identity, None).await;
    client.hello().await;
    let host = host_of(&mut client).await;
    // About 24 MB: more than the 256-chunk output ring holds even at 64 KiB a
    // chunk, so the stalled viewer must fall behind.
    let ResponseBody::TerminalOpened { terminal } = client
        .request(ClientRequest::TerminalOpen {
            thread_id: None,
            host: host.clone(),
            cwd: daemon.workspace.to_string_lossy().into_owned(),
            shell: Some("/bin/sh".into()),
            args: vec![
                "-c".into(),
                r#"sleep 0.5; awk 'BEGIN { for (i=1;i<=170000;i++) printf "line %d %0130d\n", i, i }'"#
                    .into(),
            ],
            cols: 160,
            rows: 24,
        })
        .await
        .unwrap()
    else {
        panic!("expected terminal")
    };
    let ResponseBody::TerminalAttached { .. } = client
        .request(ClientRequest::TerminalAttach {
            terminal_id: terminal.terminal_id.clone(),
            cols: Some(160),
            rows: Some(24),
            reply_positions_v2: true,
            snapshot_parts: None,
        })
        .await
        .unwrap()
    else {
        panic!("expected attach")
    };
    // Never ack while the command runs: the viewer stops at its credit window
    // and the session keeps answering.
    tokio::time::timeout(Duration::from_secs(120), async {
        loop {
            let ResponseBody::Terminals { terminals } = client
                .request(ClientRequest::TerminalList { thread_id: None })
                .await
                .unwrap()
            else {
                panic!("expected list")
            };
            if terminals
                .iter()
                .any(|t| t.terminal_id == terminal.terminal_id && t.exit.is_some())
            {
                break;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("terminal exited");

    // Ack everything sent so far (the daemon clamps it to what it sent).
    client
        .send(ClientRequest::TerminalAck {
            terminal_id: terminal.terminal_id.clone(),
            up_to_chunk: u64::MAX,
        })
        .await;
    let snapshot = loop {
        let SecureFrame::Binary(bytes) = client.next_any().await else {
            continue;
        };
        assert!(bytes.len() <= rein_transport::DEFAULT_MAX_FRAME_BYTES);
        let frame = BinaryFrame::decode(&bytes).unwrap();
        assert_eq!(frame.stream_id, terminal.stream_id);
        if frame.kind == BinaryKind::PtySnapshot {
            break frame;
        }
        assert_eq!(frame.kind, BinaryKind::PtyOutput);
    };
    let ansi = String::from_utf8_lossy(&snapshot.payload);
    assert!(
        ansi.contains("line 170000 "),
        "the snapshot ends on the screen"
    );
    assert_eq!(host_of(&mut client).await, host);
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn terminal_ownership_uses_the_verified_device_not_the_hello_claim() {
    // Regression for E8: a remote client may claim any device id in Hello.
    // Ownership and the terminal audit must name the key's registry entry.
    let client_identity = device_identity();
    let key = client_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("dev_real", key, PairScope::ALL.to_vec())
        .expect("persist");
    let daemon = boot_with(Arc::clone(&service), devices).await;
    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    client.hello_as("dev_attacker").await;
    let host = host_of(&mut client).await;
    let cwd = tempfile::tempdir().expect("cwd");
    let cwd_string = cwd.path().to_string_lossy().to_string();
    let opened = client
        .request(ClientRequest::TerminalOpen {
            thread_id: None,
            host,
            cwd: cwd_string,
            shell: Some("/bin/sh".into()),
            args: Vec::new(),
            cols: 80,
            rows: 24,
        })
        .await
        .expect("open terminal");
    match opened {
        ResponseBody::TerminalOpened { terminal } => {
            assert!(terminal.terminal_id.as_str().starts_with("term_"));
        }
        other => panic!("unexpected terminal response: {other:?}"),
    }
    let audit = std::fs::read_to_string(
        daemon
            .dir
            .as_ref()
            .expect("tempdir")
            .path()
            .join("terminal-audit.log"),
    )
    .expect("terminal audit");
    assert!(
        audit.contains("dev_real"),
        "audit must name the verified device: {audit}"
    );
    assert!(
        !audit.contains("dev_attacker"),
        "audit trusted the Hello claim: {audit}"
    );
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn mcp_app_requests_name_a_journaled_app_and_need_approve_to_reach_its_server() {
    // ADR-149: an app request names only a thread and a tool call; the daemon
    // finds the app in the journal. A viewer may show a rendered app but not
    // call its tools or read its resources.
    let viewer_identity = device_identity();
    let admin_identity = device_identity();
    let viewer_key = viewer_identity.public().noise_public;
    let admin_key = admin_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity())
            .with_policy(PairingPolicy::new([viewer_key, admin_key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("viewer", viewer_key, vec![PairScope::View])
        .expect("persist");
    devices
        .insert_scoped("admin", admin_key, PairScope::ALL.to_vec())
        .expect("persist");
    let daemon = boot_with(Arc::clone(&service), devices).await;
    let app_requests = |thread: &rein_protocol::ThreadId| {
        let mcp = |request| ClientRequest::Mcp { request };
        vec![
            mcp(rein_protocol::McpRequest::ReadAppDocument {
                thread_id: thread.clone(),
                tool_call_id: "call_1".into(),
                offset: 0,
                digest: None,
            }),
            mcp(rein_protocol::McpRequest::GetAppTool {
                thread_id: thread.clone(),
                tool_call_id: "call_1".into(),
                tool: "refresh".into(),
            }),
            mcp(rein_protocol::McpRequest::CallAppTool {
                thread_id: thread.clone(),
                tool_call_id: "call_1".into(),
                tool: "refresh".into(),
                arguments: serde_json::json!({}),
            }),
            mcp(rein_protocol::McpRequest::ReadAppResource {
                thread_id: thread.clone(),
                tool_call_id: "call_1".into(),
                uri: "ui://chart/data.json".into(),
            }),
        ]
    };

    let mut admin = SecureClient::connect_in(&daemon, admin_identity, None, 12).await;
    admin.hello().await;
    let host = host_of(&mut admin).await;
    let created = match admin
        .request(create_thread_request(host))
        .await
        .expect("create a thread")
    {
        ResponseBody::ThreadCreated { thread_id, .. } => thread_id,
        other => panic!("unexpected create response: {other:?}"),
    };
    // A thread this computer does not have, and a thread whose call showed
    // no app, are refused before anything reaches an MCP server.
    for request in app_requests(&rein_protocol::ThreadId::new("th_unknown")) {
        let refused = admin.request(request).await.expect_err("unknown thread");
        assert_eq!(refused.code, rein_protocol::ProtoErrorCode::NotFound);
        assert!(
            refused.message.contains("not on this computer"),
            "{refused:?}"
        );
    }
    for request in app_requests(&created) {
        let refused = admin.request(request).await.expect_err("no app");
        assert_eq!(refused.code, rein_protocol::ProtoErrorCode::NotFound);
        assert!(refused.message.contains("showed no MCP App"), "{refused:?}");
    }
    admin.close().await;

    let mut viewer = SecureClient::connect(&daemon, viewer_identity, None).await;
    viewer.hello().await;
    let [document, info, call, resource] =
        <[ClientRequest; 4]>::try_from(app_requests(&created)).unwrap_or_else(|_| unreachable!());
    // Showing an app is viewing the thread: the scope lets it through.
    for request in [document, info] {
        let refused = viewer.request(request).await.expect_err("no app");
        assert_eq!(refused.code, rein_protocol::ProtoErrorCode::NotFound);
    }
    for request in [call, resource] {
        let denied = viewer
            .request(request)
            .await
            .expect_err("a viewer may not reach the app's server");
        assert_eq!(denied.code, rein_protocol::ProtoErrorCode::Forbidden);
    }
    viewer.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_view_only_device_cannot_read_a_file_diff() {
    // A diff carries file contents. It needs the files scope even though the
    // rest of the thread view is readable with `view` alone.
    let viewer_identity = device_identity();
    let admin_identity = device_identity();
    let viewer_key = viewer_identity.public().noise_public;
    let admin_key = admin_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity())
            .with_policy(PairingPolicy::new([viewer_key, admin_key])),
    ));
    // A diff of an unauthorised root is refused before the scope check, which
    // would let this test pass without the fix. Only a thread workspace becomes
    // an authorised root at runtime, so the admin opens one in a real directory.
    let workspace = tempfile::tempdir().expect("workspace");
    std::fs::write(workspace.path().join("secret.txt"), "top secret\n").expect("secret");
    let workspace_path = workspace.path().display().to_string();

    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("viewer", viewer_key, vec![PairScope::View])
        .expect("persist");
    devices
        .insert_scoped("admin", admin_key, PairScope::ALL.to_vec())
        .expect("persist");
    let daemon = boot_with(Arc::clone(&service), devices).await;

    let mut admin = SecureClient::connect_in(&daemon, admin_identity, None, 12).await;
    admin.hello().await;
    let host = host_of(&mut admin).await;
    admin
        .request(create_thread_in(host, &workspace_path))
        .await
        .expect("the admin may create the thread that authorises the workspace");
    admin.close().await;

    let mut client = SecureClient::connect(&daemon, viewer_identity, None).await;
    client.hello().await;
    let host = host_of(&mut client).await;

    let denied = client
        .request(ClientRequest::FsDiff {
            host: host.clone(),
            workspace: workspace_path.clone(),
            path: "secret.txt".into(),
            against: rein_protocol::DiffAgainst::Head,
        })
        .await
        .expect_err("view-only may not read a file diff");
    assert_eq!(denied.code, rein_protocol::ProtoErrorCode::Forbidden);

    let denied = client
        .request(ClientRequest::FsTurnChanges {
            host: host.clone(),
            workspace: workspace_path.clone(),
            thread_id: rein_protocol::ThreadId::new("th_1"),
            turn_id: rein_protocol::TurnId::new("turn_1"),
        })
        .await
        .expect_err("view-only may not read a turn's changes");
    assert_eq!(denied.code, rein_protocol::ProtoErrorCode::Forbidden);
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_direct_pairing_grants_exactly_the_requested_scopes() {
    // `reind pair --direct --scope files` writes the scopes into the pairing
    // file; the daemon arms them, and the device that pairs holds only those.
    // Nothing pre-enables PSK pairing: the watcher's live secret must.
    let client_identity = device_identity();
    let service = Arc::new(secure(SecureOptions::new(device_identity())));
    let daemon = boot_with(Arc::clone(&service), Arc::new(DeviceRegistry::in_memory())).await;
    let psk = [0x42u8; TOKEN_LEN];
    rein_daemon::remote::pairing::write_direct_pairing(
        daemon.dir.as_ref().unwrap().path(),
        &rein_daemon::remote::DirectPairingFile {
            psk: hex::encode(psk),
            expires_at: chrono::Utc::now().timestamp() + 120,
            endpoints: vec!["127.0.0.1:1".into()],
            label: None,
            scopes: vec![PairScope::View, PairScope::Files],
            loopback_only: false,
        },
    )
    .unwrap();
    tokio::time::timeout(Duration::from_secs(10), async {
        while service.psk() != Some(psk) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon never armed the direct pairing");

    let mut client = SecureClient::connect(&daemon, client_identity.clone(), Some(psk)).await;
    client.hello().await;
    let host = host_of(&mut client).await;
    let denied = client
        .request(create_thread_request(host))
        .await
        .expect_err("approve was not granted");
    assert_eq!(denied.code, rein_protocol::ProtoErrorCode::Forbidden);
    let auth = daemon
        .devices
        .authorization(&client_identity.public().noise_public)
        .expect("recorded");
    assert_eq!(auth.provenance, rein_daemon::remote::Provenance::Direct);
    assert_eq!(auth.scopes, vec![PairScope::View, PairScope::Files]);
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn updating_the_machine_needs_the_admin_scope() {
    // A device paired for viewing and files learns it may not update this
    // machine, and the daemon refuses every step of it (ADR-095).
    let client_identity = device_identity();
    let service = Arc::new(secure(SecureOptions::new(device_identity())));
    let daemon = boot_with(Arc::clone(&service), Arc::new(DeviceRegistry::in_memory())).await;
    let psk = [0x43u8; TOKEN_LEN];
    write_pairing(
        daemon.dir.as_ref().unwrap().path(),
        psk,
        120,
        vec![PairScope::View, PairScope::Files],
    );
    wait_for_secret(&service, psk).await;

    let mut client = SecureClient::connect(&daemon, client_identity, Some(psk)).await;
    match client.hello().await {
        ResponseBody::Hello {
            self_update,
            connect_sign_in,
            ..
        } => {
            let self_update = self_update.expect("this daemon reports it");
            assert!(!self_update.allowed, "no admin scope");
            assert!(
                !connect_sign_in,
                "a paired device may never sign this computer in (ADR-096)"
            );
        }
        other => panic!("unexpected hello: {other:?}"),
    }
    for request in [
        ClientRequest::PrepareHostUpdate {
            request_id: "r1".into(),
        },
        ClientRequest::CommitHostUpdate {
            request_id: "r1".into(),
            stop_running_turns: true,
            stop_terminals: None,
        },
        ClientRequest::CancelHostUpdate {
            request_id: "r1".into(),
        },
    ] {
        let denied = client
            .request(request)
            .await
            .expect_err("admin was not granted");
        assert_eq!(denied.code, rein_protocol::ProtoErrorCode::Forbidden);
    }
    client.close().await;
    daemon.stop().await;
}

/// Writes a direct pairing file into `dir`, as `reind pair --direct` does.
fn write_pairing(
    dir: &std::path::Path,
    psk: [u8; TOKEN_LEN],
    expires_in: i64,
    scopes: Vec<PairScope>,
) {
    rein_daemon::remote::pairing::write_direct_pairing(
        dir,
        &rein_daemon::remote::DirectPairingFile {
            psk: hex::encode(psk),
            expires_at: chrono::Utc::now().timestamp() + expires_in,
            endpoints: vec!["127.0.0.1:1".into()],
            label: Some("direct pairing test".into()),
            scopes,
            loopback_only: false,
        },
    )
    .unwrap();
}

/// Waits until the running watcher armed `psk`.
async fn wait_for_secret(service: &SecureService, psk: [u8; TOKEN_LEN]) {
    tokio::time::timeout(Duration::from_secs(10), async {
        while service.psk() != Some(psk) {
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
    })
    .await
    .expect("the daemon never armed the direct pairing");
}

/// Dials `/secure` with `psk` and expects the daemon to reject it.
async fn expect_rejected(daemon: &TestDaemon, identity: DeviceIdentity, psk: [u8; TOKEN_LEN]) {
    let public = identity.public().noise_public;
    let mut engine = EngineConfig::new(
        [21u8; SESSION_ID_LEN],
        identity,
        daemon.service.public_identity().noise_public,
    );
    engine.psk = Some(psk);
    let paths = vec![ClientPath::websocket(
        TransportPathKind::Direct,
        format!("ws://{}/secure", daemon.addr),
    )];
    let mut client = Client::connect(ClientConfig::new(engine, paths)).expect("start client");
    let outcome = tokio::time::timeout(SECURE_WAIT, async {
        loop {
            match client.recv().await {
                Some(ClientEvent::Closed { reason }) => return reason,
                Some(ClientEvent::Established(_)) => panic!("a consumed secret paired a device"),
                Some(_) => {}
                None => panic!("the client stopped without a reason"),
            }
        }
    })
    .await
    .expect("timed out waiting for the rejection");
    // A refused handshake closes the socket right after the `Reject` packet;
    // depending on flush timing the client reports either the daemon's reason
    // or that the path stopped. Either way it must never have been established.
    assert!(
        outcome.contains("not paired")
            || outcome.contains("revoked")
            || outcome.contains("transport client stopped"),
        "unexpected rejection reason: {outcome}"
    );
    assert!(
        !daemon.service.is_allowed(&public),
        "a rejected device ended up on the allowlist"
    );
    client.close().await;
}

/// Dials `/secure` as an unpaired device with no PSK and expects a refusal.
async fn expect_refused_without_secret(daemon: &TestDaemon, identity: DeviceIdentity) {
    let public = identity.public().noise_public;
    let mut engine = EngineConfig::new(
        [22u8; SESSION_ID_LEN],
        identity,
        daemon.service.public_identity().noise_public,
    );
    engine.psk = None;
    let paths = vec![ClientPath::websocket(
        TransportPathKind::Direct,
        format!("ws://{}/secure", daemon.addr),
    )];
    let mut client = Client::connect(ClientConfig::new(engine, paths)).expect("start client");
    let outcome = tokio::time::timeout(SECURE_WAIT, async {
        loop {
            match client.recv().await {
                Some(ClientEvent::Closed { reason }) => return reason,
                Some(ClientEvent::Established(_)) => {
                    panic!("a device without the secret was admitted")
                }
                Some(_) => {}
                None => panic!("the client stopped without a reason"),
            }
        }
    })
    .await
    .expect("timed out waiting for the rejection");
    assert!(
        outcome.contains("device is not paired"),
        "the daemon must answer a plain unpaired device with NotPaired, got: {outcome}"
    );
    assert!(
        !daemon.service.is_allowed(&public),
        "a device without the secret ended up on the allowlist"
    );
    client.close().await;
}

/// Dials with `psk` and reports whether the session was ever established
/// within `window`.
/// Dial with `psk` and wait for the outcome: `Ok(())` is a session,
/// `Err(reason)` is the handshake failure or refusal. Waits on that event, never on
/// a fixed window, so a loaded machine cannot turn "not answered yet" into
/// "refused".
async fn dial_outcome(
    daemon: &TestDaemon,
    identity: DeviceIdentity,
    psk: [u8; TOKEN_LEN],
) -> Result<(), String> {
    let mut engine = EngineConfig::new(
        [23u8; SESSION_ID_LEN],
        identity,
        daemon.service.public_identity().noise_public,
    );
    engine.psk = Some(psk);
    let paths = vec![ClientPath::websocket(
        TransportPathKind::Direct,
        format!("ws://{}/secure", daemon.addr),
    )];
    let mut client = Client::connect(ClientConfig::new(engine, paths)).expect("start client");
    let outcome = tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match client.recv().await {
                Some(ClientEvent::Established(_)) => return Ok(()),
                Some(ClientEvent::Closed { reason }) => return Err(reason),
                // A wrong secret fails the initiator's IKpsk2 attempt (it
                // cannot open message 2): the first handshake error is the
                // terminal answer. The client keeps retrying with backoff and
                // never reports `Closed`, so this is the event to wait on.
                Some(ClientEvent::Error { message, .. }) if message.contains("handshake") => {
                    return Err(message);
                }
                Some(_) => {}
                None => return Err("the client stopped without a reason".to_owned()),
            }
        }
    })
    .await
    .expect("timed out waiting for the handshake outcome");
    client.close().await;
    outcome
}

fn assert_untouched(daemon: &TestDaemon, key: &[u8; 32], armed: [u8; TOKEN_LEN]) {
    assert!(
        !daemon.service.is_allowed(key),
        "a device without the secret was allowlisted"
    );
    assert_eq!(
        daemon.service.psk(),
        Some(armed),
        "a wrong secret burned the armed one"
    );
    assert_eq!(
        daemon.devices.scopes_for_key(key),
        None,
        "a wrong secret recorded a device"
    );
}

#[tokio::test]
async fn a_wrong_psk_is_refused_and_touches_nothing() {
    // Round 6 P0: IKpsk2 message 1 cannot prove the secret. A wrong one used to
    // allowlist the key, burn the secret and record the device.
    for armed_via_set_psk in [false, true] {
        let armed = [0x7eu8; TOKEN_LEN];
        let options = SecureOptions::new(device_identity());
        let service = Arc::new(secure(if armed_via_set_psk {
            options
        } else {
            options.with_psk(armed)
        }));
        if armed_via_set_psk {
            service.set_psk(armed);
        }
        let daemon = boot(Arc::clone(&service)).await;
        let attacker = device_identity();
        let key = attacker.public().noise_public;
        let refusal = dial_outcome(&daemon, attacker.clone(), [0x11u8; TOKEN_LEN]).await;
        match refusal {
            Ok(()) => panic!("a wrong secret established a session"),
            Err(reason) => assert!(
                reason.contains("handshake failed") || reason.contains("device is not paired"),
                "a wrong secret must fail the handshake, got: {reason}"
            ),
        }
        // The wrong-secret client could not finish the handshake, so it never
        // sent the first record that would let the daemon record the device.
        assert_untouched(&daemon, &key, armed);

        // The same key cannot come back over plain IK either.
        expect_refused_without_secret(&daemon, attacker).await;
        assert_untouched(&daemon, &key, armed);

        // And the failed attempt did not lock the real device out.
        let phone = device_identity();
        let mut client = SecureClient::connect(&daemon, phone.clone(), Some(armed)).await;
        client.hello().await;
        assert!(service.is_allowed(&phone.public().noise_public));
        assert_eq!(service.psk(), None, "the correct pairing consumes the PSK");
        assert!(
            daemon
                .devices
                .scopes_for_key(&phone.public().noise_public)
                .is_some()
        );
        client.close().await;
        daemon.stop().await;
    }
}

#[tokio::test]
async fn a_paired_device_that_lost_its_ticket_reconnects_plainly() {
    // Round 6 N1: the device was admitted and the secret consumed, but the
    // socket dropped before the ticket arrived. It still holds the stale
    // secret and no ticket; it must not retry IKpsk2 forever.
    let stale = [0x44u8; TOKEN_LEN];
    let identity = device_identity();
    let service = Arc::new(secure(
        SecureOptions::new(device_identity())
            .with_policy(PairingPolicy::new([identity.public().noise_public])),
    ));
    let daemon = boot(Arc::clone(&service)).await;
    assert_eq!(service.psk(), None);
    let mut client = SecureClient::connect(&daemon, identity, Some(stale)).await;
    client.hello().await;
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_secret_armed_by_the_watcher_enables_psk_pairing() {
    // Regression for E1: `SecureOptions::new` with no `with_psk`, then arm
    // through the real file watcher. `set_psk` must open the pairing window.
    let client_identity = device_identity();
    let service = Arc::new(secure(SecureOptions::new(device_identity())));
    let devices = Arc::new(DeviceRegistry::in_memory());
    let daemon = boot_with(Arc::clone(&service), Arc::clone(&devices)).await;
    let psk = [0x5bu8; TOKEN_LEN];
    write_pairing(
        daemon.dir.as_ref().unwrap().path(),
        psk,
        120,
        vec![PairScope::View],
    );
    wait_for_secret(&service, psk).await;
    assert!(
        !service.is_allowed(&client_identity.public().noise_public),
        "the device must not be allowed before it pairs"
    );

    let mut client = SecureClient::connect(&daemon, client_identity.clone(), Some(psk)).await;
    client.hello().await;
    assert!(
        service.is_allowed(&client_identity.public().noise_public),
        "a watcher-armed secret must pair the device"
    );
    assert_eq!(
        devices.scopes_for_key(&client_identity.public().noise_public),
        Some(vec![PairScope::View])
    );
    assert_eq!(
        service.psk(),
        None,
        "a completed pairing must consume the watcher-armed secret"
    );
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_consumed_direct_pairing_cannot_be_reused_after_a_restart() {
    // Regression for E2: consuming the secret must delete the file durably, so
    // a restart before expiry never re-arms the same QR for a second device.
    let dir = tempfile::tempdir().expect("tempdir");
    let identity = device_identity();
    let psk = [0x6cu8; TOKEN_LEN];
    write_pairing(
        dir.path(),
        psk,
        300,
        vec![PairScope::View, PairScope::Approve],
    );

    let service = Arc::new(secure(SecureOptions::new(identity.clone())));
    let devices = Arc::new(DeviceRegistry::in_memory());
    let daemon = boot_at(
        dir.path().to_path_buf(),
        Arc::clone(&service),
        Arc::clone(&devices),
        None,
    )
    .await;
    wait_for_secret(&service, psk).await;
    let first_identity = device_identity();
    let mut first = SecureClient::connect(&daemon, first_identity.clone(), Some(psk)).await;
    first.hello().await;
    assert!(service.is_allowed(&first_identity.public().noise_public));
    assert_eq!(service.psk(), None, "the secret is single use");
    assert!(
        rein_daemon::remote::pairing::read_direct_pairing(dir.path())
            .unwrap()
            .is_none(),
        "consuming the secret must delete direct-pairing.json before granting access"
    );
    first.close().await;
    daemon.stop().await;

    // Restart before the original expiry with the same data directory.
    let service = Arc::new(secure(SecureOptions::new(identity)));
    let devices = Arc::new(DeviceRegistry::in_memory());
    let daemon = boot_at(
        dir.path().to_path_buf(),
        Arc::clone(&service),
        Arc::clone(&devices),
        None,
    )
    .await;
    tokio::time::sleep(Duration::from_millis(300)).await;
    assert_eq!(service.psk(), None, "a restart re-armed a consumed secret");
    expect_rejected(&daemon, device_identity(), psk).await;
    daemon.stop().await;
}

#[tokio::test]
async fn an_expired_direct_pairing_file_is_deleted() {
    // Regression for E3: docs promised removal; the watcher must delete it.
    let dir = tempfile::tempdir().expect("tempdir");
    let service = Arc::new(secure(SecureOptions::new(device_identity())));
    let daemon = boot_at(
        dir.path().to_path_buf(),
        Arc::clone(&service),
        Arc::new(DeviceRegistry::in_memory()),
        None,
    )
    .await;
    write_pairing(dir.path(), [0x7du8; TOKEN_LEN], -1, vec![PairScope::View]);
    let path = rein_daemon::remote::pairing::direct_pairing_path(dir.path());
    tokio::time::timeout(Duration::from_secs(10), async {
        while path.exists() {
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    })
    .await
    .expect("an expired direct pairing file was left on disk");
    assert_eq!(service.psk(), None);
    daemon.stop().await;
}

#[tokio::test]
async fn the_watcher_never_replaces_or_clears_an_operator_secret() {
    // Regression for E3: an operator's REIN_PAIRING_PSK is not the watcher's
    // to replace, and expiry must not clear it.
    let operator = [0x11u8; TOKEN_LEN];
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_psk(operator),
    ));
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = boot_at(
        dir.path().to_path_buf(),
        Arc::clone(&service),
        Arc::new(DeviceRegistry::in_memory()),
        None,
    )
    .await;

    write_pairing(dir.path(), [0x22u8; TOKEN_LEN], 120, vec![PairScope::View]);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        service.psk(),
        Some(operator),
        "a direct pairing file replaced the operator secret"
    );

    write_pairing(dir.path(), [0x22u8; TOKEN_LEN], -1, vec![PairScope::View]);
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        service.psk(),
        Some(operator),
        "direct pairing expiry cleared the operator secret"
    );
    daemon.stop().await;
}

#[tokio::test]
async fn the_pairing_secret_pairs_one_device_even_when_handshakes_race() {
    let psk = [0x33u8; TOKEN_LEN];
    let service = Arc::new(secure(SecureOptions::new(device_identity()).with_psk(psk)));
    let daemon = boot(Arc::clone(&service)).await;
    let mut attempts = Vec::new();
    for index in 0..6u8 {
        let identity = device_identity();
        let addr = daemon.addr;
        let daemon_key = service.public_identity().noise_public;
        attempts.push(tokio::spawn(async move {
            let mut engine = EngineConfig::new([20 + index; SESSION_ID_LEN], identity, daemon_key);
            engine.psk = Some(psk);
            let paths = vec![ClientPath::websocket(
                TransportPathKind::Direct,
                format!("ws://{addr}/secure"),
            )];
            let mut client =
                Client::connect(ClientConfig::new(engine, paths)).expect("start client");
            let outcome = tokio::time::timeout(SECURE_WAIT, async {
                loop {
                    match client.recv().await {
                        Some(ClientEvent::Established(_)) => return true,
                        Some(ClientEvent::Closed { .. }) | None => return false,
                        Some(_) => {}
                    }
                }
            })
            .await
            .unwrap_or(false);
            client.close().await;
            outcome
        }));
    }
    let mut established = 0;
    for attempt in attempts {
        if attempt.await.unwrap() {
            established += 1;
        }
    }
    assert_eq!(established, 1, "one QR must pair exactly one device");
    assert_eq!(service.allowed_devices().len(), 1);
    assert_eq!(service.psk(), None);
    daemon.stop().await;
}

#[tokio::test]
async fn a_pairing_whose_registry_write_fails_is_refused_not_admitted() {
    // K3(a): the pairing hook only logged a registry write failure, then the
    // device was still allowed -> a phantom "paired" device whose every
    // request is Forbidden. The hook is fallible now: NotPaired, no allowlist.
    let dir = tempfile::tempdir().expect("tempdir");
    let path = dir.path().join("devices.json");
    std::fs::create_dir(&path).expect("a directory in place of the registry file");
    let devices = Arc::new(DeviceRegistry::open(&path));
    let psk = [0x7eu8; TOKEN_LEN];
    let service = Arc::new(secure(SecureOptions::new(device_identity()).with_psk(psk)));
    let daemon = boot_with(Arc::clone(&service), Arc::clone(&devices)).await;
    let identity = device_identity();
    expect_rejected(&daemon, identity.clone(), psk).await;
    assert!(
        devices
            .authorization(&identity.public().noise_public)
            .is_none(),
        "a pairing whose authorisation could not be recorded must not be admitted"
    );
    daemon.stop().await;
}

#[cfg(unix)]
#[tokio::test]
async fn a_consumed_pairing_that_cannot_be_deleted_is_not_rearmed_on_restart() {
    // K3(b): if the consumed file cannot be deleted, a restart re-armed the
    // same PSK. The failed delete now leaves a consumed marker the watcher
    // honours.
    use std::os::unix::fs::PermissionsExt;

    let dir = tempfile::tempdir().expect("tempdir");
    let psk = [0x7fu8; TOKEN_LEN];
    write_pairing(dir.path(), psk, 300, vec![PairScope::View]);
    // Pre-create the marker so the best-effort write can succeed while the
    // directory itself is read-only; deleting the pairing file cannot.
    std::fs::write(dir.path().join("direct-pairing.consumed"), b"").expect("marker");

    let mut permissions = std::fs::metadata(dir.path())
        .expect("metadata")
        .permissions();
    permissions.set_mode(0o555);
    std::fs::set_permissions(dir.path(), permissions).expect("read-only dir");
    let failed = rein_daemon::remote::pairing::invalidate_direct_pairing(dir.path(), &psk);
    let mut permissions = std::fs::metadata(dir.path())
        .expect("metadata")
        .permissions();
    permissions.set_mode(0o755);
    std::fs::set_permissions(dir.path(), permissions).expect("writable dir");
    assert!(
        failed.is_err(),
        "an undeletable consumed file must still be reported"
    );
    assert!(
        rein_daemon::remote::pairing::direct_pairing_path(dir.path()).exists(),
        "the fixture must still show the failed delete"
    );

    // Restart on the same data directory before the original expiry.
    let service = Arc::new(secure(SecureOptions::new(device_identity())));
    let daemon = boot_at(
        dir.path().to_path_buf(),
        Arc::clone(&service),
        Arc::new(DeviceRegistry::in_memory()),
        None,
    )
    .await;
    tokio::time::sleep(Duration::from_secs(3)).await;
    assert_eq!(
        service.psk(),
        None,
        "a restart re-armed a consumed direct pairing"
    );
    expect_rejected(&daemon, device_identity(), psk).await;
    daemon.stop().await;
}

fn assert_upload_not_found(result: Result<ResponseBody, ProtoError>, upload_id: &str) {
    let error = result.expect_err("another device must not see this upload");
    assert_eq!(error.code, ProtoErrorCode::NotFound);
    assert!(
        error.message.contains(upload_id),
        "the error should name the upload: {error:?}"
    );
}

#[tokio::test]
async fn an_upload_is_owned_by_the_device_that_opened_it() {
    // K4: any paired device could append to, query, commit or abort another
    // device's upload by id. An upload now belongs to the key the handshake
    // authenticated, so it follows the device across reconnects.
    let owner = device_identity();
    let other = device_identity();
    let allowed = PairingPolicy::new([owner.public().noise_public, other.public().noise_public]);
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(allowed),
    ));
    let daemon = boot(Arc::clone(&service)).await;

    let mut a = SecureClient::connect_in(&daemon, owner.clone(), None, 11).await;
    let mut b = SecureClient::connect_in(&daemon, other, None, 22).await;
    a.hello_as("dev_upload_owner").await;
    b.hello_as("dev_upload_other").await;

    let bytes = b"an upload belongs to the device that opened it";
    let split = bytes.len() / 2;
    let hash = blake3::hash(bytes).to_hex().to_string();
    let ResponseBody::UploadStarted { upload } = a
        .request(ClientRequest::BeginUpload {
            name: "owned.txt".into(),
            size: bytes.len() as u64,
            mime_hint: None,
        })
        .await
        .expect("begin upload")
    else {
        panic!("unexpected BeginUpload response");
    };
    a.send_chunk(upload.stream_id, 0, &bytes[..split])
        .await
        .expect("the owner may append");

    assert_upload_not_found(
        b.request(ClientRequest::QueryUpload {
            upload_id: upload.upload_id.clone(),
        })
        .await,
        &upload.upload_id,
    );
    let append = b
        .send_chunk(upload.stream_id, 1, &bytes[split..])
        .await
        .expect_err("another device must not append");
    assert!(
        append.contains(&upload.upload_id),
        "the chunk error should name the upload: {append}"
    );
    assert_upload_not_found(
        b.request(ClientRequest::CommitUpload {
            upload_id: upload.upload_id.clone(),
            blake3: hash.clone(),
        })
        .await,
        &upload.upload_id,
    );
    assert_upload_not_found(
        b.request(ClientRequest::AbortUpload {
            upload_id: upload.upload_id.clone(),
        })
        .await,
        &upload.upload_id,
    );

    // The owner reconnects as a new secure session: ownership follows the
    // device key, not the connection that opened it.
    let upload_id = upload.upload_id.clone();
    let stream_id = upload.stream_id;
    a.close().await;
    let mut resumed = SecureClient::connect_in(&daemon, owner, None, 33).await;
    resumed.hello_as("dev_upload_owner").await;
    let ResponseBody::UploadStatus { upload: status } = resumed
        .request(ClientRequest::QueryUpload {
            upload_id: upload_id.clone(),
        })
        .await
        .expect("the owner may resume")
    else {
        panic!("unexpected QueryUpload response");
    };
    assert_eq!(status.received_bytes, split as u64);
    resumed
        .send_chunk(stream_id, 1, &bytes[split..])
        .await
        .expect("the owner may append after reconnecting");
    let ResponseBody::UploadCommitted { blob } = resumed
        .request(ClientRequest::CommitUpload {
            upload_id,
            blake3: hash,
        })
        .await
        .expect("the owner may commit")
    else {
        panic!("unexpected CommitUpload response");
    };
    assert_eq!(blob.size, bytes.len() as u64);

    resumed.close().await;
    b.close().await;
    daemon.stop().await;
}

/// Round 6 follow-up: an attacker armed with a wrong secret reaches the
/// forged-first-record branch over a real WebSocket, is told `NotPaired`, and
/// touches nothing.
#[tokio::test]
async fn a_forged_open_record_over_the_websocket_is_refused_and_touches_nothing() {
    use futures::{SinkExt, StreamExt};
    use rein_transport::noise::{Handshake, HandshakeConfig};
    use rein_transport::wire::{Packet, PacketKind, RejectReason};
    use tokio_tungstenite::tungstenite::Message;

    let secret = [0x5au8; TOKEN_LEN];
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_psk(secret),
    ));
    let daemon = boot(Arc::clone(&service)).await;
    let attacker = device_identity();
    let session = [31u8; SESSION_ID_LEN];
    let wrong = [0x11u8; TOKEN_LEN];
    let (mut ws, _) = tokio_tungstenite::connect_async(format!("ws://{}/secure", daemon.addr))
        .await
        .expect("connect");
    let (_handshake, message) = Handshake::start_initiator(&HandshakeConfig {
        session_id: &session,
        local_static: attacker.noise_secret(),
        remote_static: Some(&service.public_identity().noise_public),
        psk: Some(&wrong),
    })
    .expect("start");
    let send = |kind, body: Vec<u8>| {
        Message::Binary(
            Packet {
                kind,
                session_id: session,
                body,
            }
            .encode()
            .into(),
        )
    };
    ws.send(send(PacketKind::Handshake, message))
        .await
        .expect("send message 1");
    let _msg2 = ws.next().await.expect("message 2").expect("ws");
    ws.send(send(PacketKind::Record, vec![0xAB; 64]))
        .await
        .expect("send forged record");
    let answer = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("the daemon must answer the forged record")
        .expect("a frame")
        .expect("ws");
    let Message::Binary(bytes) = answer else {
        panic!("expected a binary reject, got {answer:?}");
    };
    let packet = Packet::decode(&bytes).expect("packet");
    assert_eq!(packet.kind, PacketKind::Reject);
    assert_eq!(
        packet.body.first().copied().and_then(RejectReason::from_u8),
        Some(RejectReason::NotPaired)
    );
    assert!(!service.is_allowed(&attacker.public().noise_public));
    assert_eq!(service.psk(), Some(secret), "the secret must stay armed");
    daemon.stop().await;
}

#[tokio::test]
async fn a_direct_pairing_from_the_ui_pairs_a_device_over_the_network_listener() {
    // The UI creates the pairing through the protocol; the QR's PSK must be
    // enough for a fresh device to pair over the dedicated network port, with
    // exactly the requested scopes, without rein-connect.
    let admin_identity = device_identity();
    let admin_key = admin_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([admin_key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("dev_admin", admin_key, PairScope::ALL.to_vec())
        .expect("persist");
    let daemon = boot_with(Arc::clone(&service), Arc::clone(&devices)).await;
    let mut admin = SecureClient::connect(&daemon, admin_identity, None).await;
    admin.hello().await;

    let ResponseBody::NetworkAccess {
        listening, port, ..
    } = admin
        .request(ClientRequest::SetNetworkAccess { enabled: true })
        .await
        .expect("enable network access")
    else {
        panic!("unexpected network access response");
    };
    assert!(listening, "the network listener must bind");
    assert_eq!(
        daemon.network.snapshot().port,
        port,
        "the daemon handle and the protocol must report the same listener"
    );

    let offer = admin
        .request(ClientRequest::CreateDirectPairing {
            scopes: vec![PairScope::View],
            label: Some("lan test".into()),
        })
        .await
        .expect("create a direct pairing");
    let (uri, addresses, scopes, expires_at) = match offer {
        ResponseBody::DirectPairingOffer {
            uri,
            addresses,
            scopes,
            expires_at,
        } => (uri, addresses, scopes, expires_at),
        other => panic!("unexpected pairing response: {other:?}"),
    };
    assert_eq!(scopes, vec![PairScope::View]);
    assert!(
        !addresses.is_empty(),
        "the offer must carry a dialable candidate"
    );
    assert!(expires_at > chrono::Utc::now().timestamp());

    let payload = rein_transport::pairing::PairingPayload::decode(&uri).expect("decode payload");
    assert_eq!(
        payload.daemon_public,
        service.public_identity().noise_public
    );
    assert_eq!(
        service.psk(),
        Some(payload.psk),
        "the offer must arm exactly its own secret"
    );

    // Dial the network listener (loopback reaches the wildcard bind in tests).
    let phone = device_identity();
    let mut engine = EngineConfig::new(
        [0x41u8; SESSION_ID_LEN],
        phone.clone(),
        payload.daemon_public,
    );
    engine.psk = Some(payload.psk);
    let paths = vec![ClientPath::websocket(
        TransportPathKind::Direct,
        format!("ws://127.0.0.1:{port}/secure"),
    )];
    let mut client = Client::connect(ClientConfig::new(engine, paths)).expect("start client");
    tokio::time::timeout(Duration::from_secs(60), async {
        loop {
            match client.recv().await {
                Some(ClientEvent::Established(_)) => return,
                Some(ClientEvent::Closed { reason }) => {
                    panic!("the phone was refused on the network listener: {reason}")
                }
                Some(_) => {}
                None => panic!("the phone stopped before pairing"),
            }
        }
    })
    .await
    .expect("timed out waiting for the direct pairing");

    let phone_key = phone.public().noise_public;
    assert!(service.is_allowed(&phone_key));
    assert_eq!(
        devices.scopes_for_key(&phone_key),
        Some(vec![PairScope::View])
    );
    assert_eq!(service.psk(), None, "pairing consumes the one-time secret");
    client.close().await;
    admin.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn network_settings_are_admin_only() {
    let viewer_identity = device_identity();
    let viewer_key = viewer_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([viewer_key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("dev_viewer", viewer_key, vec![PairScope::View])
        .expect("persist");
    let daemon = boot_with(Arc::clone(&service), devices).await;
    let mut viewer = SecureClient::connect(&daemon, viewer_identity, None).await;
    viewer.hello().await;

    assert!(
        matches!(
            viewer
                .request(ClientRequest::GetNetworkAccess)
                .await
                .expect("reading the state needs only view"),
            ResponseBody::NetworkAccess { .. }
        ),
        "a view device may see the listener state"
    );
    for request in [
        ClientRequest::SetNetworkAccess { enabled: true },
        ClientRequest::CreateDirectPairing {
            scopes: Vec::new(),
            label: None,
        },
        ClientRequest::CancelDirectPairing,
    ] {
        let denied = viewer
            .request(request.clone())
            .await
            .expect_err("network settings are administrative");
        assert_eq!(
            denied.code,
            rein_protocol::ProtoErrorCode::Forbidden,
            "{request:?}"
        );
    }
    viewer.close().await;
    daemon.stop().await;
}

/// A device that may add others hands out only what it holds (ADR-289).
#[tokio::test]
async fn a_direct_pairing_never_grants_more_than_its_creator_holds() {
    let creator = device_identity();
    let key = creator.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("dev_admin", key, vec![PairScope::View, PairScope::Admin])
        .expect("persist");
    let daemon = boot_with(Arc::clone(&service), devices).await;
    let mut client = SecureClient::connect(&daemon, creator, None).await;
    client.hello().await;
    client
        .request(ClientRequest::SetNetworkAccess { enabled: true })
        .await
        .expect("enable network access");

    // Naming no scopes asks for all of them, so it is refused too.
    for scopes in [vec![PairScope::Terminal], Vec::new()] {
        let denied = client
            .request(ClientRequest::CreateDirectPairing {
                scopes: scopes.clone(),
                label: None,
            })
            .await
            .expect_err("a scope the creator does not hold");
        assert_eq!(denied.code, ProtoErrorCode::Forbidden, "{scopes:?}");
        assert_eq!(service.psk(), None, "a refused offer arms nothing");
    }

    let ResponseBody::DirectPairingOffer { scopes, .. } = client
        .request(ClientRequest::CreateDirectPairing {
            scopes: vec![PairScope::Admin],
            label: None,
        })
        .await
        .expect("a scope it holds")
    else {
        panic!("unexpected pairing response");
    };
    assert_eq!(scopes, vec![PairScope::View, PairScope::Admin]);
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_newer_direct_pairing_file_replaces_the_previous_offer() {
    // The CLI and the UI both drive `<data_dir>/direct-pairing.json`. A second
    // offer must replace the first one the watcher applied; only an operator
    // secret (`REIN_PAIRING_PSK`) keeps precedence.
    let service = Arc::new(secure(SecureOptions::new(device_identity())));
    let devices = Arc::new(DeviceRegistry::in_memory());
    let daemon = boot_with(Arc::clone(&service), Arc::clone(&devices)).await;
    let dir = daemon.dir.as_ref().unwrap().path();

    let first = [0x71u8; TOKEN_LEN];
    write_pairing(dir, first, 120, vec![PairScope::View]);
    wait_for_secret(&service, first).await;

    let second = [0x72u8; TOKEN_LEN];
    write_pairing(dir, second, 120, vec![PairScope::View, PairScope::Files]);
    wait_for_secret(&service, second).await;

    let phone = device_identity();
    let mut client = SecureClient::connect(&daemon, phone.clone(), Some(second)).await;
    client.hello().await;
    assert_eq!(
        devices.scopes_for_key(&phone.public().noise_public),
        Some(vec![PairScope::View, PairScope::Files]),
        "the second offer's scopes must be the ones armed"
    );
    assert_eq!(service.psk(), None);
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_large_editor_read_is_omitted_on_a_secure_session() {
    // The secure transport closes a session whose frame is over its bound, so
    // the request handler must choose the secure frame limit from the
    // connection's origin. The read is under the editor's 2 MiB limit, but its
    // escaped JSON is over one frame; it must come back typed instead.
    let client_identity = device_identity();
    let allowed = PairingPolicy::new([client_identity.public().noise_public]);
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(allowed),
    ));
    let daemon = boot(Arc::clone(&service)).await;
    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    client.hello().await;
    let host = match client
        .request(ClientRequest::ListHosts)
        .await
        .expect("hosts")
    {
        ResponseBody::Hosts { hosts } => hosts[0].host_id.clone(),
        other => panic!("unexpected host response: {other:?}"),
    };

    let workspace = tempfile::tempdir().expect("workspace");
    let content = "\"".repeat(400 * 1024);
    std::fs::write(workspace.path().join("big.txt"), &content).expect("write");
    let workspace_path = workspace
        .path()
        .to_str()
        .expect("utf-8 workspace")
        .to_owned();
    client
        .request(ClientRequest::AddProject {
            host: host.clone(),
            source: ProjectSource::Existing {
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
            assert_eq!(file.content_omitted, Some(FsOmitted::TooLarge));
            assert!(file.content.is_none());
            assert!(file.truncated);
        }
        other => panic!("unexpected read response: {other:?}"),
    }

    client.close().await;
    daemon.stop().await;
}

fn webhook_task(daemon: &TestDaemon) -> ScheduleDraft {
    ScheduleDraft {
        name: "View-scope webhook".into(),
        host: daemon.host.clone(),
        workspace_path: daemon.workspace.display().to_string(),
        harness: HarnessKind::ClaudeCode,
        agent_id: None,
        model: "fake-model".into(),
        reasoning_effort: None,
        fast: None,
        runtime_mode: RuntimeMode::ApprovalRequired,
        prompt: "Review {{body.ref}}".into(),
        schedule: ScheduleSpec::Webhook,
        webhook_filters: None,
        timezone: "UTC".into(),
        destination: ScheduleDestination::NewThread,
        enabled: true,
    }
}

#[tokio::test]
async fn a_view_only_device_never_sees_a_webhook_path() {
    let client_identity = device_identity();
    let key = client_identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("viewer", key, vec![PairScope::View])
        .expect("persist");
    let daemon = boot_with(Arc::clone(&service), devices).await;

    let first = daemon
        .schedules
        .create(webhook_task(&daemon))
        .await
        .expect("create a webhook task");
    let first_secret = first
        .webhook_path
        .as_deref()
        .expect("path")
        .strip_prefix("/webhooks/")
        .expect("prefix")
        .to_owned();

    let mut client = SecureClient::connect(&daemon, client_identity, None).await;
    client.hello().await;

    // A live change reaches the view client as a raw frame with no path in it.
    let second = daemon
        .schedules
        .create(webhook_task(&daemon))
        .await
        .expect("create a second webhook task");
    let second_secret = second
        .webhook_path
        .as_deref()
        .expect("path")
        .strip_prefix("/webhooks/")
        .expect("prefix")
        .to_owned();
    let event_frame = loop {
        let text = client.read_raw_text().await;
        assert!(
            !text.contains(&first_secret) && !text.contains(&second_secret),
            "a raw event frame leaked a webhook path: {text}"
        );
        let frame: ServerFrame = serde_json::from_str(&text).expect("parse frame");
        if matches!(frame, ServerFrame::ScheduleEvent { .. }) {
            break text;
        }
    };
    assert!(
        event_frame.contains("schedule_event"),
        "the view client should receive the change event: {event_frame}"
    );
    assert!(
        event_frame.contains("\"webhook_path_set\":true"),
        "the event still says a URL exists: {event_frame}"
    );

    // The raw list answer carries no path either.
    let (frames, result) = client.request_frames(ClientRequest::ListSchedules).await;
    assert!(
        result.is_ok(),
        "a view device may read the list: {result:?}"
    );
    assert!(!frames.is_empty());
    for frame in &frames {
        assert!(
            !frame.contains(&first_secret) && !frame.contains(&second_secret),
            "a raw list frame leaked a webhook path: {frame}"
        );
    }
    match result.expect("list answer") {
        ResponseBody::Schedules { tasks } => {
            assert_eq!(tasks.len(), 2);
            assert!(tasks.iter().all(|task| task.webhook_path_set));
        }
        other => panic!("unexpected list answer: {other:?}"),
    }

    // Revealing the secret is admin-only.
    let denied = client
        .request(ClientRequest::GetScheduleWebhookUrl {
            task_id: first.task_id.clone(),
        })
        .await
        .expect_err("a view-only device must not reveal the path");
    assert_eq!(denied.code, ProtoErrorCode::Forbidden);
    assert!(!denied.message.contains(&first_secret));

    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn saving_memory_settings_answers_with_the_devices_own_reach() {
    // A view + admin device may change settings but not memories: the view
    // a save returns says so, as `GetSettings` does.
    let identity = device_identity();
    let key = identity.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity()).with_policy(PairingPolicy::new([key])),
    ));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_scoped("settings", key, vec![PairScope::View, PairScope::Admin])
        .expect("persist");
    let daemon = boot_with(Arc::clone(&service), devices).await;
    let mut client = SecureClient::connect(&daemon, identity, None).await;
    client.hello().await;
    let saved = client
        .request(ClientRequest::Memory {
            request: rein_protocol::MemoryRequest::SetSettings {
                update: rein_protocol::MemorySettingsUpdate {
                    enabled: Some(true),
                    ..rein_protocol::MemorySettingsUpdate::default()
                },
            },
        })
        .await
        .expect("admin may change memory settings");
    let ResponseBody::MemorySettings { settings } = saved else {
        panic!("{saved:?}");
    };
    assert!(settings.editable);
    assert!(!settings.can_write, "no approve scope: {settings:?}");
    client.close().await;
    daemon.stop().await;
}

/// A device signed in to the computer's account, as the relay lists it.
fn account_device(id: &str, identity: &DeviceIdentity) -> rein_protocol::ConnectDevice {
    use base64::Engine as _;
    rein_protocol::ConnectDevice {
        id: id.into(),
        kind: rein_protocol::ConnectDeviceKind::Mobile,
        name: "Phone".into(),
        machine_id: None,
        proof_public_key: String::new(),
        noise_static_public_key: Some(
            base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(identity.public().noise_public),
        ),
        platform: Some("android".into()),
        created_at: chrono::Utc::now(),
        last_seen: None,
        revoked_at: None,
        scopes: PairScope::DEFAULT.to_vec(),
        account_trusted: true,
        link_expires_at: None,
        host_machine_id: None,
    }
}

/// A phone paired over the LAN that also signs in to the account holds both
/// grants on one key. Signing the account out drops one grant; the session
/// stays up when the LAN pairing still allows everything it could do.
#[tokio::test]
async fn signing_the_account_out_keeps_a_lan_session_its_pairing_covers() {
    let phone = device_identity();
    let key = phone.public().noise_public;
    let service = Arc::new(secure(SecureOptions::new(device_identity())));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_direct(key, PairScope::DEFAULT.to_vec())
        .expect("persist");
    service.allow(key);
    let daemon = boot_with(Arc::clone(&service), Arc::clone(&devices)).await;
    rein_daemon::remote::apply_connect_snapshot(
        &service,
        &devices,
        &[account_device("phone", &phone)],
    );

    let mut client = SecureClient::connect(&daemon, phone.clone(), None).await;
    client.hello().await;
    assert_eq!(service.session_count(), 1);

    // The account signs out: its snapshot no longer lists the phone.
    rein_daemon::remote::apply_connect_snapshot(&service, &devices, &[]);
    assert_eq!(
        service.session_count(),
        1,
        "the LAN pairing still allows everything the session could do"
    );
    assert_eq!(
        devices.scopes_for_key(&key),
        Some(PairScope::normalize(PairScope::DEFAULT.to_vec()))
    );
    client
        .request(ClientRequest::ListHosts)
        .await
        .expect("the same session is still served");
    client.close().await;
    daemon.stop().await;
}

/// The same, but the LAN pairing is view-only: the session could do more
/// than what is left, so it ends, and the phone reconnects with `view`.
#[tokio::test]
async fn signing_the_account_out_restarts_a_session_its_pairing_narrows() {
    let phone = device_identity();
    let key = phone.public().noise_public;
    let service = Arc::new(secure(SecureOptions::new(device_identity())));
    let devices = Arc::new(DeviceRegistry::in_memory());
    devices
        .insert_direct(key, vec![PairScope::View])
        .expect("persist");
    service.allow(key);
    let daemon = boot_with(Arc::clone(&service), Arc::clone(&devices)).await;
    rein_daemon::remote::apply_connect_snapshot(
        &service,
        &devices,
        &[account_device("phone", &phone)],
    );
    let mut client = SecureClient::connect_in(&daemon, phone.clone(), None, 41).await;
    client.hello().await;
    assert_eq!(service.session_count(), 1);

    rein_daemon::remote::apply_connect_snapshot(&service, &devices, &[]);
    assert_eq!(service.session_count(), 0, "the narrowed session ended");
    assert!(service.is_allowed(&key), "the LAN pairing still admits it");
    client.close().await;

    let mut again = SecureClient::connect_in(&daemon, phone, None, 42).await;
    again.hello().await;
    again
        .request(ClientRequest::ListHosts)
        .await
        .expect("view is left");
    assert_eq!(devices.scopes_for_key(&key), Some(vec![PairScope::View]));
    again.close().await;
    daemon.stop().await;
}

/// An account link lapses mid-connection, on the computer's own clock: the
/// session's next request is refused at once, and the daemon's expiry timer
/// ends the session. A phone whose LAN pairing covers what it could do keeps
/// its session on the same kind of key.
#[tokio::test]
async fn a_lapsed_account_link_ends_its_session_and_a_lan_pairing_stays() {
    use std::sync::atomic::{AtomicI64, Ordering};
    let phone = device_identity();
    let phone_key = phone.public().noise_public;
    let both = device_identity();
    let both_key = both.public().noise_public;
    let service = Arc::new(secure(SecureOptions::new(device_identity())));
    let devices = Arc::new(DeviceRegistry::in_memory());
    let start = chrono::Utc::now();
    let offset = Arc::new(AtomicI64::new(0));
    let held = {
        let offset = Arc::clone(&offset);
        move || start + chrono::TimeDelta::seconds(offset.load(Ordering::SeqCst))
    };
    devices.set_clock(Arc::new(held.clone()));
    devices
        .insert_direct(both_key, PairScope::DEFAULT.to_vec())
        .expect("persist");
    service.allow(both_key);
    let daemon = boot_with(Arc::clone(&service), Arc::clone(&devices)).await;
    let expires = Some(start + chrono::TimeDelta::minutes(10));
    rein_daemon::remote::apply_connect_snapshot(
        &service,
        &devices,
        &[
            rein_protocol::ConnectDevice {
                link_expires_at: expires,
                ..account_device("phone", &phone)
            },
            rein_protocol::ConnectDevice {
                link_expires_at: expires,
                ..account_device("both", &both)
            },
        ],
    );
    let mut on_account = SecureClient::connect_in(&daemon, phone, None, 51).await;
    on_account.hello().await;
    let mut on_lan = SecureClient::connect_in(&daemon, both, None, 52).await;
    on_lan.hello().await;
    assert_eq!(service.session_count(), 2);

    // The link lapses while the session is open: its next request is
    // refused, before the timer has done anything.
    offset.store(12 * 60, Ordering::SeqCst);
    let refused = on_account
        .request(ClientRequest::ListHosts)
        .await
        .expect_err("a lapsed link is refused");
    assert_eq!(refused.code, ProtoErrorCode::Forbidden);

    // The clock is set again (as after a wall-clock jump); the timer wakes
    // and ends the session. The LAN-paired one stays up.
    devices.set_clock(Arc::new(held));
    tokio::time::timeout(Duration::from_secs(10), async {
        while service.session_count() != 1 {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
    })
    .await
    .expect("the daemon ended the lapsed session");
    assert!(!service.is_allowed(&phone_key));
    assert!(
        devices.key_for_device("phone").is_none(),
        "the lapsed grant left"
    );
    assert!(service.is_allowed(&both_key));
    on_lan
        .request(ClientRequest::ListHosts)
        .await
        .expect("the LAN pairing still serves the same session");
    on_account.close().await;
    on_lan.close().await;
    daemon.stop().await;
}

/// Writes an SSH pairing (ADR-142): a direct pairing file that pairs over
/// loopback only, as `reind pair --ssh` writes it.
fn write_ssh_pairing(dir: &std::path::Path, psk: [u8; TOKEN_LEN]) {
    rein_daemon::remote::pairing::write_direct_pairing(
        dir,
        &rein_daemon::remote::DirectPairingFile {
            psk: hex::encode(psk),
            expires_at: chrono::Utc::now().timestamp() + 120,
            endpoints: vec!["127.0.0.1:1".into()],
            label: Some("ssh pairing test".into()),
            scopes: PairScope::ALL.to_vec(),
            loopback_only: true,
        },
    )
    .unwrap();
}

#[tokio::test]
async fn an_ssh_pairing_is_armed_for_loopback_only_and_pairs_through_the_forward() {
    let service = Arc::new(secure(SecureOptions::new(device_identity())));
    let daemon = boot_with(Arc::clone(&service), Arc::new(DeviceRegistry::in_memory())).await;
    let psk = [0x61u8; TOKEN_LEN];
    write_ssh_pairing(daemon.dir.as_ref().unwrap().path(), psk);
    wait_for_secret(&service, psk).await;
    // A LAN or tailnet peer is refused this secret (the transport's
    // `a_loopback_only_secret_pairs_only_over_loopback`); the SSH forward
    // ends on loopback, where it pairs.
    assert!(service.psk_is_loopback_only());
    let desktop = device_identity();
    let key = desktop.public().noise_public;
    let mut client = SecureClient::connect(&daemon, desktop, Some(psk)).await;
    client.hello().await;
    assert!(service.is_allowed(&key));
    assert_eq!(
        daemon.devices.authorization(&key).expect("recorded").scopes,
        PairScope::ALL.to_vec()
    );
    client.close().await;
    daemon.stop().await;
}

#[tokio::test]
async fn a_device_that_revokes_itself_hears_the_answer_and_pairs_again_only_with_a_new_code() {
    // Remove on a computer added over SSH (ADR-142): the desktop revokes its
    // own key for that computer over the session that key holds. The answer
    // arrives before the session ends, another device's pairing stays, the
    // revoked key is refused, and it pairs again only with a new code.
    let removed = device_identity();
    let removed_key = removed.public().noise_public;
    let other = device_identity();
    let other_key = other.public().noise_public;
    let service = Arc::new(secure(
        SecureOptions::new(device_identity())
            .with_policy(PairingPolicy::new([removed_key, other_key])),
    ));
    let daemon = boot(Arc::clone(&service)).await;

    let mut client = SecureClient::connect_in(&daemon, removed.clone(), None, 0x51).await;
    client.hello().await;
    let answer = client
        .request(ClientRequest::RevokeDirectDevice {
            key: hex::encode(removed_key),
        })
        .await
        .expect("the revoke is answered before the session ends");
    let ResponseBody::DirectDevices { devices } = answer else {
        panic!("unexpected answer: {answer:?}");
    };
    assert_eq!(
        devices
            .iter()
            .map(|device| device.key.clone())
            .collect::<Vec<_>>(),
        vec![hex::encode(other_key)]
    );
    // Then its sessions end and the key is off the transport.
    let closed = tokio::time::timeout(SECURE_WAIT, async {
        loop {
            match client.client.recv().await {
                Some(ClientEvent::Closed { .. }) | None => return,
                Some(_) => {}
            }
        }
    })
    .await;
    assert!(closed.is_ok(), "the revoked session must end");
    assert!(!service.is_allowed(&removed_key));

    // The other pairing is intact.
    let mut kept = SecureClient::connect_in(&daemon, other, None, 0x52).await;
    kept.hello().await;
    kept.close().await;

    // With no code armed the revoked key stays out, whatever it presents.
    let psk = [0x62u8; TOKEN_LEN];
    expect_rejected(&daemon, removed.clone(), psk).await;
    assert!(!service.is_allowed(&removed_key));
    // Once somebody here makes a new code, the same device pairs with it.
    write_ssh_pairing(daemon.dir.as_ref().unwrap().path(), psk);
    wait_for_secret(&service, psk).await;
    assert_eq!(dial_outcome(&daemon, removed, psk).await, Ok(()));
    assert!(service.is_allowed(&removed_key));
    assert_eq!(service.psk(), None, "a code works once");
    daemon.stop().await;
}
