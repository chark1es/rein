//! Reproducible latency benchmarks for host connect & reconnect paths (ADR-178).
//!
//! Run explicitly (ignored by default):
//! ```sh
//! cargo test -p rein-daemon --test integration connect_timing:: -- --ignored --nocapture --test-threads=1
//! ```
//!
//! For relay benchmarks (`t2_relay_connect_timing`, `t3c_relay_restart_timing`),
//! set `REIN_TEST_DATABASE_URL` pointing at a Postgres 17 database (same as
//! `relay_ci.rs`). Direct, socket-drop, daemon-restart and desktop-local
//! benchmarks run with no external dependencies.

use std::collections::VecDeque;
use std::io::{Read as _, Write as _};
use std::net::{SocketAddr, TcpStream};
use std::path::Path;
use std::process::{Command, Stdio};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::Utc;
use futures::{SinkExt as _, StreamExt as _};
use rein_connect::api::{AppState, build_state, router as connect_router};
use rein_connect::config::Config as ConnectConfig;
use rein_connect::crypto::random_b64;
use rein_connect::store::NewDevice;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::remote::{ConnectClient, Credentials, ProofKey, TailscaleMode};
use rein_daemon::threads::ThreadManagerOptions;
use rein_harness::FakeHarness;
use rein_protocol::{
    ClientFrame, ClientRequest, ConnectDeviceKind, DeviceInfo, PROTOCOL_VERSION, PairScope,
    RelayFrame, RelayFrameKind, RelayOpen, RelayServerEvent, RelayService, ResponseBody,
    ServerFrame, Topic, TransportPathKind,
};
use rein_transport::client::{Client, ClientConfig, ClientEvent, ClientPath};
use rein_transport::engine::{
    Effect, EngineConfig, PathSpec, SESSION_EXPIRED_REASON, TransportEngine,
};
use rein_transport::keys::{DeviceIdentity, FileKeyStore, load_or_create};
use rein_transport::relay::{
    RelayConnector, RelayError, RelayFrame as WireRelayFrame, RelayRequest,
};
use rein_transport::server::{SecureOptions, SecureService};
use rein_transport::session::AppFrame;
use rein_transport::wire::SESSION_ID_LEN;
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

const RUNS: usize = 20;

fn bench_runs() -> usize {
    std::env::var("REIN_BENCH_RUNS")
        .ok()
        .and_then(|v| v.parse().ok())
        .unwrap_or(RUNS)
}

fn summarize(label: &str, samples_ms: &[f64]) {
    let mut sorted = samples_ms.to_vec();
    sorted.sort_by(|a, b| a.total_cmp(b));
    let n = sorted.len();
    let p50 = percentile(&sorted, 50.0);
    let p95 = percentile(&sorted, 95.0);
    let min = sorted.first().copied().unwrap_or(0.0);
    let max = sorted.last().copied().unwrap_or(0.0);
    println!("BENCH {label}: n={n} p50={p50:.2}ms p95={p95:.2}ms min={min:.2}ms max={max:.2}ms");
}

fn percentile(sorted: &[f64], pct: f64) -> f64 {
    if sorted.is_empty() {
        return 0.0;
    }
    let idx = ((pct / 100.0) * (sorted.len() as f64 - 1.0)).round() as usize;
    sorted[idx.min(sorted.len() - 1)]
}

// ---------------------------------------------------------------------------
// DelayProxy: realistic ordered TCP one-way latency injection + socket drop
// ---------------------------------------------------------------------------

struct AbortOnDrop(JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

enum ProxyCut {
    Drop,
    Freeze,
}

struct DelayProxy {
    addr: SocketAddr,
    cut_tx: Arc<Mutex<Vec<oneshot::Sender<ProxyCut>>>>,
    shutdown: oneshot::Sender<()>,
    task: JoinHandle<()>,
}

impl DelayProxy {
    async fn start(upstream: SocketAddr, one_way: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind delay proxy");
        let addr = listener.local_addr().expect("proxy addr");
        let cut_tx: Arc<Mutex<Vec<oneshot::Sender<ProxyCut>>>> = Arc::new(Mutex::new(Vec::new()));
        let cut_ref = Arc::clone(&cut_tx);
        let (shutdown_tx, mut shutdown_rx) = oneshot::channel::<()>();

        let task = tokio::spawn(async move {
            loop {
                tokio::select! {
                    _ = &mut shutdown_rx => break,
                    accepted = listener.accept() => {
                        let Ok((client, _)) = accepted else { break };
                        let _ = client.set_nodelay(true);
                        let cut_ref = Arc::clone(&cut_ref);
                        tokio::spawn(async move {
                            // Inject TCP SYN/SYN-ACK setup delay (1 full RTT = 2 * one_way).
                            if !one_way.is_zero() {
                                tokio::time::sleep(one_way * 2).await;
                            }
                            let Ok(server) = tokio::net::TcpStream::connect(upstream).await else {
                                return;
                            };
                            let _ = server.set_nodelay(true);
                            let (cut_tx, cut_rx) = oneshot::channel::<ProxyCut>();
                            cut_ref.lock().unwrap().push(cut_tx);
                            let frozen = Arc::new(std::sync::atomic::AtomicBool::new(false));
                            let (cr, cw) = client.into_split();
                            let (sr, sw) = server.into_split();
                            let mut c2s = tokio::spawn(forward_delayed(
                                cr,
                                sw,
                                one_way,
                                Arc::clone(&frozen),
                            ));
                            let mut s2c = tokio::spawn(forward_delayed(
                                sr,
                                cw,
                                one_way,
                                Arc::clone(&frozen),
                            ));
                            tokio::select! {
                                cut = cut_rx => {
                                    match cut {
                                        Ok(ProxyCut::Freeze) => {
                                            // Half-open silent socket: swallow all further traffic
                                            // without closing TCP until peers close on their own.
                                            frozen.store(true, std::sync::atomic::Ordering::SeqCst);
                                            let _ = tokio::join!(&mut c2s, &mut s2c);
                                        }
                                        _ => {
                                            c2s.abort();
                                            s2c.abort();
                                        }
                                    }
                                }
                                _ = &mut c2s => { s2c.abort(); }
                                _ = &mut s2c => { c2s.abort(); }
                            }
                        });
                    }
                }
            }
        });

        Self {
            addr,
            cut_tx,
            shutdown: shutdown_tx,
            task,
        }
    }

    fn drop_active(&self) {
        let senders: Vec<_> = self.cut_tx.lock().unwrap().drain(..).collect();
        for tx in senders {
            let _ = tx.send(ProxyCut::Drop);
        }
    }

    fn freeze_active(&self) {
        let senders: Vec<_> = self.cut_tx.lock().unwrap().drain(..).collect();
        for tx in senders {
            let _ = tx.send(ProxyCut::Freeze);
        }
    }

    async fn stop(self) {
        self.drop_active();
        let _ = self.shutdown.send(());
        self.task.abort();
        let _ = self.task.await;
    }
}

type DelayQueue = Arc<Mutex<VecDeque<(Instant, Vec<u8>)>>>;

async fn forward_delayed(
    mut reader: tokio::net::tcp::OwnedReadHalf,
    mut writer: tokio::net::tcp::OwnedWriteHalf,
    delay: Duration,
    frozen: Arc<std::sync::atomic::AtomicBool>,
) {
    let queue: DelayQueue = Arc::new(Mutex::new(VecDeque::new()));
    let notify = Arc::new(Notify::new());
    let done = Arc::new(std::sync::atomic::AtomicBool::new(false));

    let q_write = Arc::clone(&queue);
    let n_write = Arc::clone(&notify);
    let d_write = Arc::clone(&done);
    let f_write = Arc::clone(&frozen);
    let _writer_guard = AbortOnDrop(tokio::spawn(async move {
        loop {
            let next = q_write.lock().unwrap().pop_front();
            match next {
                Some((release_at, data)) => {
                    let now = Instant::now();
                    if release_at > now {
                        tokio::time::sleep(release_at - now).await;
                    }
                    if f_write.load(std::sync::atomic::Ordering::SeqCst) {
                        continue;
                    }
                    if writer.write_all(&data).await.is_err() {
                        return;
                    }
                }
                None => {
                    if d_write.load(std::sync::atomic::Ordering::SeqCst) {
                        return;
                    }
                    n_write.notified().await;
                }
            }
        }
    }));

    let mut buf = [0u8; 16 * 1024];
    loop {
        match reader.read(&mut buf).await {
            Ok(0) | Err(_) => break,
            Ok(n) => {
                if frozen.load(std::sync::atomic::Ordering::SeqCst) {
                    continue;
                }
                let release_at = Instant::now() + delay;
                queue
                    .lock()
                    .unwrap()
                    .push_back((release_at, buf[..n].to_vec()));
                notify.notify_one();
            }
        }
    }
    done.store(true, std::sync::atomic::Ordering::SeqCst);
    notify.notify_one();
    // Wait briefly for queued bytes to drain on clean EOF; aborted immediately on drop.
    tokio::time::sleep(delay + Duration::from_millis(5)).await;
}

// ---------------------------------------------------------------------------
// Daemon & Client helpers
// ---------------------------------------------------------------------------

struct RunningDaemon {
    addr: SocketAddr,
    daemon_pub: [u8; 32],
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl RunningDaemon {
    async fn start(
        data_dir: &Path,
        bind_addr: SocketAddr,
        allowed_client: Option<[u8; 32]>,
    ) -> Self {
        let mut config = Config::with_data_dir(data_dir);
        config.bind = bind_addr;
        config.tailscale = TailscaleMode::Off;
        let mut builder = DaemonBuilder::new(config)
            .with_harness(Arc::new(FakeHarness::new()))
            .with_lifecycle(ThreadManagerOptions::default())
            .without_title_agents();

        let daemon_identity =
            load_or_create(&FileKeyStore::new(data_dir.join("transport-identity")))
                .expect("daemon identity");
        let daemon_pub = daemon_identity.public().noise_public;

        if let Some(client_pub) = allowed_client {
            let service = Arc::new(SecureService::new(SecureOptions::new(daemon_identity)));
            service.allow(client_pub);
            let registry = Arc::new(rein_daemon::remote::DeviceRegistry::open(
                data_dir.join("devices.json"),
            ));
            registry.arm_direct(vec![PairScope::View, PairScope::Approve]);
            registry
                .complete_direct(client_pub)
                .expect("admit direct client");
            builder = builder.with_secure(service).with_devices(registry);
        }

        let daemon = builder.build().await.expect("build daemon");
        let bound = daemon.bind().await.expect("bind daemon");
        let addr = bound.addrs()[0];
        let (tx, rx) = oneshot::channel();
        let task = tokio::spawn(async move {
            bound
                .serve(async move {
                    let _ = rx.await;
                })
                .await
        });
        Self {
            addr,
            daemon_pub,
            shutdown: Some(tx),
            task,
        }
    }

    async fn stop(mut self) {
        if let Some(tx) = self.shutdown.take() {
            let _ = tx.send(());
        }
        let _ = self.task.await;
    }
}

fn test_device() -> DeviceInfo {
    DeviceInfo {
        device_id: "bench-client".into(),
        name: "bench".into(),
        platform: "linux".into(),
        app_version: "2.7.0".into(),
    }
}

fn encode_frame(id: u64, body: ClientRequest) -> AppFrame {
    let text = serde_json::to_string(&ClientFrame { id, body }).expect("serialize frame");
    AppFrame::text(text)
}

async fn recv_response(client: &mut Client, expected_id: u64) -> ResponseBody {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let event = tokio::time::timeout_at(deadline, client.recv())
            .await
            .expect("timed out waiting for client response")
            .expect("client channel closed");
        match event {
            ClientEvent::Frame(frame) if !frame.binary => {
                let text = String::from_utf8_lossy(&frame.payload);
                if let Ok(ServerFrame::Response { id, result }) =
                    serde_json::from_str::<ServerFrame>(&text)
                {
                    if id == expected_id {
                        return result.expect("daemon returned error response");
                    }
                }
            }
            ClientEvent::Closed { reason } => panic!("client closed unexpectedly: {reason}"),
            _ => {}
        }
    }
}

async fn wait_established(client: &mut Client) -> rein_transport::session::ResumeTicket {
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    loop {
        let event = tokio::time::timeout_at(deadline, client.recv())
            .await
            .expect("timed out waiting for established")
            .expect("client channel closed");
        match event {
            ClientEvent::Established(ticket) => return ticket,
            ClientEvent::Closed { reason } => panic!("client closed before established: {reason}"),
            _ => {}
        }
    }
}

/// Runs the application connect sequence (`Hello` + `Subscribe` + `ListThreads`)
/// matching the shipping client's protocol sequence (ADR-178).
///
/// Set `REIN_BENCH_SEQ=sequential` to run the pre-ADR-178 sequential round-trip
/// sequence (`Hello` → wait → `Subscribe` → wait → `ListThreads`) with the exact
/// same harness for apples-to-apples comparisons.
async fn run_app_handshake_and_list(client: &mut Client) {
    run_bootstrap(client, false).await;
}

/// A changed boot id invalidates the store's warm list only after Hello.
/// Wait for subscription readiness before sending WatchThreads and ListThreads
/// together. The old client also waited for Hello before sending Subscribe.
async fn run_bootstrap(client: &mut Client, boot_changed: bool) {
    let sequential = std::env::var("REIN_BENCH_SEQ").as_deref() == Ok("sequential");
    client
        .send(encode_frame(
            1,
            ClientRequest::Hello {
                protocol_version: PROTOCOL_VERSION,
                device: test_device(),
            },
        ))
        .await
        .expect("send hello");
    if sequential {
        assert!(matches!(
            recv_response(client, 1).await,
            ResponseBody::Hello { .. }
        ));
    }
    client
        .send(encode_frame(
            2,
            ClientRequest::Subscribe {
                watch_damaged_threads: None,
                since_boot_id: None,
                topics: vec![Topic::All],
                since_seq: None,
                accepts_snapshot: true,
                thread_ids: Some(vec![]),
            },
        ))
        .await
        .expect("send subscribe");
    let wait_ready = sequential || boot_changed;
    if wait_ready {
        if !sequential {
            assert!(matches!(
                recv_response(client, 1).await,
                ResponseBody::Hello { .. }
            ));
        }
        assert!(matches!(
            recv_response(client, 2).await,
            ResponseBody::Subscribed { .. }
        ));
    }
    if boot_changed {
        client
            .send(encode_frame(
                4,
                ClientRequest::WatchThreads { thread_ids: vec![] },
            ))
            .await
            .expect("send watch_threads");
    }
    client
        .send(encode_frame(
            3,
            ClientRequest::ListThreads {
                filter: Default::default(),
            },
        ))
        .await
        .expect("send list_threads");

    let mut got_hello = wait_ready;
    let mut got_sub = wait_ready;
    let mut got_watch = !boot_changed;
    let mut got_list = false;
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while !(got_hello && got_sub && got_watch && got_list) {
        let event = tokio::time::timeout_at(deadline, client.recv())
            .await
            .expect("timed out waiting for pipelined connect responses")
            .expect("client channel closed");
        match event {
            ClientEvent::Frame(frame) if !frame.binary => {
                let text = String::from_utf8_lossy(&frame.payload);
                if let Ok(ServerFrame::Response { id, result }) =
                    serde_json::from_str::<ServerFrame>(&text)
                {
                    let body = result.expect("daemon returned error response");
                    match id {
                        1 => {
                            assert!(matches!(body, ResponseBody::Hello { .. }));
                            got_hello = true;
                        }
                        2 => {
                            assert!(matches!(body, ResponseBody::Subscribed { .. }));
                            got_sub = true;
                        }
                        3 => {
                            assert!(matches!(body, ResponseBody::Threads { .. }));
                            got_list = true;
                        }
                        4 => {
                            assert!(matches!(body, ResponseBody::Ack));
                            got_watch = true;
                        }
                        _ => {}
                    }
                }
            }
            ClientEvent::Closed { reason } => panic!("client closed unexpectedly: {reason}"),
            _ => {}
        }
    }
}

// ---------------------------------------------------------------------------
// T1: Client -> Daemon Direct
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore]
async fn t1_direct_connect_timing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client_id = DeviceIdentity::generate().expect("client identity");
    let daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        Some(client_id.public().noise_public),
    )
    .await;

    let runs = bench_runs();
    for one_way_ms in [0u64, 50u64] {
        let proxy = DelayProxy::start(daemon.addr, Duration::from_millis(one_way_ms)).await;
        let mut samples = Vec::with_capacity(runs);

        for i in 0..runs {
            let mut session_id = [0u8; SESSION_ID_LEN];
            rand::fill(&mut session_id);
            let cfg = EngineConfig::new(session_id, client_id.clone(), daemon.daemon_pub);
            let path = ClientPath::websocket(
                TransportPathKind::Direct,
                format!("ws://{}/secure", proxy.addr),
            );

            let t0 = Instant::now();
            let mut client =
                Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect client");
            let _ticket = wait_established(&mut client).await;
            run_app_handshake_and_list(&mut client).await;
            let elapsed = t0.elapsed().as_secs_f64() * 1000.0;
            if i == 0 && runs > 5 {
                // Keep all runs; warmup not skipped unless desired, report honestly.
            }
            samples.push(elapsed);
            client.close().await;
        }

        summarize(&format!("T1_direct_oneway_{one_way_ms}ms"), &samples);
        proxy.stop().await;
    }

    daemon.stop().await;
}

/// Measures the exact browser/WASM direct wire path shipped to desktop, phone,
/// and web clients (`apps/ui/src/lib/client/secure.ts` + `rein-transport-wasm`):
/// `GET /secure?hs=<hex(msg1)>` with zero custom HTTP headers, duplicate binary
/// `msg1` sent on `onopen` (2.7.0 fallback), followed by pipelined
/// `Hello + Subscribe + ListThreads` (or sequential when `REIN_BENCH_SEQ=sequential`).
#[tokio::test]
#[ignore]
async fn t1_browser_query_hs_connect_timing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client_id = DeviceIdentity::generate().expect("client identity");
    let daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        Some(client_id.public().noise_public),
    )
    .await;

    let runs = bench_runs();
    let sequential = std::env::var("REIN_BENCH_SEQ").as_deref() == Ok("sequential");

    for one_way_ms in [0u64, 50u64] {
        let proxy = DelayProxy::start(daemon.addr, Duration::from_millis(one_way_ms)).await;
        let mut samples = Vec::with_capacity(runs);

        for _ in 0..runs {
            let mut session_id = [0u8; SESSION_ID_LEN];
            rand::fill(&mut session_id);
            let cfg = EngineConfig::new(session_id, client_id.clone(), daemon.daemon_pub);
            let mut engine = TransportEngine::new(cfg).expect("transport engine");
            let path_id = engine.add_path(PathSpec {
                kind: TransportPathKind::Direct,
                endpoint: format!("ws://{}/secure", proxy.addr),
            });

            let t0 = Instant::now();
            let now = || t0.elapsed().as_millis() as u64;
            let msg1 = engine
                .prepare_upgrade_handshake(path_id, now())
                .expect("prepare ?hs= msg1");
            let url = format!("ws://{}/secure?hs={}", proxy.addr, hex::encode(&msg1));
            let (mut socket, _) = tokio_tungstenite::connect_async_with_config(&url, None, true)
                .await
                .expect("browser ws connect");
            // Exact 2.7.0 fallback sent in `secure.ts` on `onopen`.
            socket
                .send(Message::Binary(msg1.into()))
                .await
                .expect("send fallback msg1");

            let mut got = [false; 3];
            let mut established = false;
            let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
            while got.iter().any(|done| !*done) {
                let msg = tokio::time::timeout_at(deadline, socket.next())
                    .await
                    .expect("timed out waiting for browser ws packet")
                    .expect("browser ws closed")
                    .expect("browser ws error");
                let Message::Binary(bytes) = msg else {
                    continue;
                };
                let effects = engine
                    .on_packet(path_id, &bytes, now())
                    .expect("engine on_packet");
                let mut outgoing = Vec::new();
                for effect in effects {
                    match effect {
                        Effect::Send { packet, .. } => outgoing.push(packet),
                        Effect::Established(_) => {
                            established = true;
                            let hello = engine
                                .send(
                                    encode_frame(
                                        1,
                                        ClientRequest::Hello {
                                            protocol_version: PROTOCOL_VERSION,
                                            device: test_device(),
                                        },
                                    ),
                                    now(),
                                )
                                .expect("send hello");
                            for eff in hello {
                                if let Effect::Send { packet, .. } = eff {
                                    outgoing.push(packet);
                                }
                            }
                            if !sequential {
                                for frame in [
                                    encode_frame(
                                        2,
                                        ClientRequest::Subscribe {
                                            watch_damaged_threads: None,
                                            since_boot_id: None,
                                            topics: vec![Topic::All],
                                            since_seq: None,
                                            accepts_snapshot: true,
                                            thread_ids: None,
                                        },
                                    ),
                                    encode_frame(
                                        3,
                                        ClientRequest::ListThreads {
                                            filter: Default::default(),
                                        },
                                    ),
                                ] {
                                    for eff in engine.send(frame, now()).expect("send pipelined") {
                                        if let Effect::Send { packet, .. } = eff {
                                            outgoing.push(packet);
                                        }
                                    }
                                }
                            }
                        }
                        Effect::Frame(frame) if !frame.binary => {
                            let text = String::from_utf8_lossy(&frame.payload);
                            if let Ok(ServerFrame::Response { id, result }) =
                                serde_json::from_str::<ServerFrame>(&text)
                            {
                                let body = result.expect("daemon returned error response");
                                match id {
                                    1 => {
                                        assert!(matches!(body, ResponseBody::Hello { .. }));
                                        got[0] = true;
                                        if sequential {
                                            for eff in engine
                                                .send(
                                                    encode_frame(
                                                        2,
                                                        ClientRequest::Subscribe {
                                                            watch_damaged_threads: None,
                                                            since_boot_id: None,
                                                            topics: vec![Topic::All],
                                                            since_seq: None,
                                                            accepts_snapshot: true,
                                                            thread_ids: None,
                                                        },
                                                    ),
                                                    now(),
                                                )
                                                .expect("send subscribe")
                                            {
                                                if let Effect::Send { packet, .. } = eff {
                                                    outgoing.push(packet);
                                                }
                                            }
                                        }
                                    }
                                    2 => {
                                        assert!(matches!(body, ResponseBody::Subscribed { .. }));
                                        got[1] = true;
                                        if sequential {
                                            for eff in engine
                                                .send(
                                                    encode_frame(
                                                        3,
                                                        ClientRequest::ListThreads {
                                                            filter: Default::default(),
                                                        },
                                                    ),
                                                    now(),
                                                )
                                                .expect("send list_threads")
                                            {
                                                if let Effect::Send { packet, .. } = eff {
                                                    outgoing.push(packet);
                                                }
                                            }
                                        }
                                    }
                                    3 => {
                                        assert!(matches!(body, ResponseBody::Threads { .. }));
                                        got[2] = true;
                                    }
                                    _ => {}
                                }
                            }
                        }
                        _ => {}
                    }
                }
                for packet in outgoing {
                    socket
                        .send(Message::Binary(packet.into()))
                        .await
                        .expect("send packet");
                }
            }
            assert!(established);
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
            let _ = socket.close(None).await;
        }

        summarize(
            &format!("T1_browser_query_hs_oneway_{one_way_ms}ms"),
            &samples,
        );
        proxy.stop().await;
    }

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// T3a: Reconnect after socket drop (direct)
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore]
async fn t3a_socket_drop_reconnect_timing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client_id = DeviceIdentity::generate().expect("client identity");
    let daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        Some(client_id.public().noise_public),
    )
    .await;

    let runs = bench_runs();
    for one_way_ms in [0u64, 50u64] {
        let proxy = DelayProxy::start(daemon.addr, Duration::from_millis(one_way_ms)).await;
        let mut samples = Vec::with_capacity(runs);

        for req_id in (10u64..).take(runs) {
            // Use an independent fresh session per drop so each sample measures
            // the first socket drop on a healthy session rather than triggering
            // flapping-peer redial backoff from 20 drops 15ms apart.
            let mut session_id = [0u8; SESSION_ID_LEN];
            rand::fill(&mut session_id);
            let cfg = EngineConfig::new(session_id, client_id.clone(), daemon.daemon_pub);
            let path = ClientPath::websocket(
                TransportPathKind::Direct,
                format!("ws://{}/secure", proxy.addr),
            );
            let mut client =
                Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect client");
            let _ = wait_established(&mut client).await;
            run_app_handshake_and_list(&mut client).await;
            tokio::time::sleep(Duration::from_millis(15)).await;

            let t0 = Instant::now();
            proxy.drop_active();
            client
                .send(encode_frame(
                    req_id,
                    ClientRequest::ListThreads {
                        filter: Default::default(),
                    },
                ))
                .await
                .expect("send list_threads across drop");
            let resp = recv_response(&mut client, req_id).await;
            assert!(matches!(resp, ResponseBody::Threads { .. }));
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
            client.close().await;
        }

        summarize(&format!("T3a_socket_drop_oneway_{one_way_ms}ms"), &samples);
        proxy.stop().await;
    }

    daemon.stop().await;
}

#[tokio::test]
#[ignore]
async fn t3a_half_open_reconnect_timing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client_id = DeviceIdentity::generate().expect("client identity");
    let daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        Some(client_id.public().noise_public),
    )
    .await;

    let runs = bench_runs().min(5);
    let proxy = DelayProxy::start(daemon.addr, Duration::from_millis(50)).await;
    let mut samples = Vec::with_capacity(runs);
    for req_id in (50u64..).take(runs) {
        let mut session_id = [0u8; SESSION_ID_LEN];
        rand::fill(&mut session_id);
        let cfg = EngineConfig::new(session_id, client_id.clone(), daemon.daemon_pub);
        let path = ClientPath::websocket(
            TransportPathKind::Direct,
            format!("ws://{}/secure", proxy.addr),
        );
        let mut client =
            Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect client");
        let _ = wait_established(&mut client).await;
        run_app_handshake_and_list(&mut client).await;
        tokio::time::sleep(Duration::from_millis(15)).await;

        let t0 = Instant::now();
        proxy.freeze_active();
        client
            .send(encode_frame(
                req_id,
                ClientRequest::ListThreads {
                    filter: Default::default(),
                },
            ))
            .await
            .expect("send across half-open");
        let resp = recv_response(&mut client, req_id).await;
        assert!(matches!(resp, ResponseBody::Threads { .. }));
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);
        client.close().await;
    }

    summarize("T3a_half_open_oneway_50ms", &samples);
    proxy.stop().await;
    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// T3b: Reconnect after daemon restart
// ---------------------------------------------------------------------------

#[tokio::test]
#[ignore]
async fn t3b_daemon_restart_reconnect_timing() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client_id = DeviceIdentity::generate().expect("client identity");
    let mut daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        Some(client_id.public().noise_public),
    )
    .await;
    let fixed_addr = daemon.addr;
    let daemon_pub = daemon.daemon_pub;

    let runs = bench_runs().min(10);
    for one_way_ms in [0u64, 50u64] {
        let proxy = DelayProxy::start(fixed_addr, Duration::from_millis(one_way_ms)).await;
        let mut samples = Vec::with_capacity(runs);

        for _ in 0..runs {
            let mut session_id = [0u8; SESSION_ID_LEN];
            rand::fill(&mut session_id);
            let cfg = EngineConfig::new(session_id, client_id.clone(), daemon_pub);
            let path = ClientPath::websocket(
                TransportPathKind::Direct,
                format!("ws://{}/secure", proxy.addr),
            );
            let mut client =
                Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect client");
            let _ticket = wait_established(&mut client).await;
            run_app_handshake_and_list(&mut client).await;

            // Restart the daemon cleanly on the same port and data_dir.
            // Stop the old listener, start the new daemon, then cut the old
            // proxy connection to simulate OS socket teardown on daemon exit
            // (in-process `bound.serve` leaves old accepted tasks alive).
            daemon.stop().await;
            daemon = RunningDaemon::start(
                dir.path(),
                fixed_addr,
                Some(client_id.public().noise_public),
            )
            .await;

            // Measure from when the old socket drops against the restarted
            // daemon until the client detects SessionExpired, opens a fresh
            // session, completes Hello + Subscribe, then receives both
            // WatchThreads and ListThreads responses.
            let t0 = Instant::now();
            proxy.drop_active();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            loop {
                match tokio::time::timeout_at(deadline, client.recv())
                    .await
                    .expect("wait for session expired")
                {
                    Some(ClientEvent::Closed { reason }) => {
                        assert!(
                            reason.contains(SESSION_EXPIRED_REASON) || reason.contains("stopped"),
                            "unexpected close reason on restart: {reason}"
                        );
                        break;
                    }
                    Some(_) => {}
                    None => break,
                }
            }
            // Client starts a fresh session immediately upon SessionExpired (ADR-091/092).
            let mut fresh_id = [0u8; SESSION_ID_LEN];
            rand::fill(&mut fresh_id);
            let fresh_cfg = EngineConfig::new(fresh_id, client_id.clone(), daemon_pub);
            let fresh_path = ClientPath::websocket(
                TransportPathKind::Direct,
                format!("ws://{}/secure", proxy.addr),
            );
            let mut fresh = Client::connect(ClientConfig::new(fresh_cfg, vec![fresh_path]))
                .expect("fresh connect");
            let _ = wait_established(&mut fresh).await;
            run_bootstrap(&mut fresh, true).await;
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
            fresh.close().await;
        }

        summarize(
            &format!("T3b_daemon_restart_oneway_{one_way_ms}ms"),
            &samples,
        );
        proxy.stop().await;
    }

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// T2 & T3c: Relay connect + Relay restart (requires REIN_TEST_DATABASE_URL)
// ---------------------------------------------------------------------------

struct RelayServer {
    addr: SocketAddr,
    base_url: String,
    kek: String,
    signing_key: String,
    state: AppState,
    task: JoinHandle<()>,
}

impl RelayServer {
    async fn start_with_listener(
        listener: TcpListener,
        db_url: &str,
        kek: String,
        signing_key: String,
        aliases: Vec<String>,
    ) -> Self {
        let addr = listener.local_addr().expect("relay addr");
        let base_url = format!("http://{addr}");
        let mut config = ConnectConfig {
            public_base_url: base_url.clone(),
            public_base_url_aliases: aliases,
            database_url: db_url.to_owned(),
            kek: kek.clone(),
            signing_key: Some(signing_key.clone()),
            allow_insecure: true,
            database_max_connections: 8,
            ..ConnectConfig::default()
        };
        config.rate_limits.per_ip_per_minute = 50_000;
        config.rate_limits.auth_per_minute = 50_000;
        config.rate_limits.pairing_per_hour = 50_000;
        config.rate_limits.relay_connects_per_minute = 50_000;
        config.normalise().expect("normalise relay config");
        let state = build_state(config).await.expect("build relay state");
        let app = connect_router(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve relay");
        });
        Self {
            addr,
            base_url,
            kek,
            signing_key,
            state,
            task,
        }
    }

    async fn start_with_keys_and_aliases(
        bind: SocketAddr,
        db_url: &str,
        kek: String,
        signing_key: String,
        aliases: Vec<String>,
    ) -> Self {
        let listener = TcpListener::bind(bind).await.expect("bind relay");
        Self::start_with_listener(listener, db_url, kek, signing_key, aliases).await
    }

    async fn graceful_stop(self) {
        self.state.relay.begin_shutdown();
        let _ = tokio::time::timeout(Duration::from_secs(3), self.state.relay.drained()).await;
        self.task.abort();
        let _ = self.task.await;
        self.state.store.pool().close().await;
    }

    async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
        self.state.store.pool().close().await;
    }
}

/// Builds a `ConnectClient` whose `POST /v1/relay/token` HTTP mint traffic
/// traverses `proxy_addr`, so relay benchmarks honestly include the URL mint RTT.
fn proxied_connect_client(
    source_dir: &Path,
    proxy_addr: SocketAddr,
    identity: &DeviceIdentity,
) -> ConnectClient {
    let mut creds = Credentials::load(source_dir)
        .expect("load credentials")
        .expect("credentials present");
    creds.connect_url = format!("http://{proxy_addr}");
    let proxy_dir = source_dir.join(format!("proxy-{}", proxy_addr.port()));
    std::fs::create_dir_all(&proxy_dir).expect("create proxy creds dir");
    creds.save(&proxy_dir).expect("save proxied credentials");
    ConnectClient::new(
        &proxy_dir,
        identity.clone(),
        ProofKey::ephemeral(identity.clone()),
    )
    .expect("proxied connect client")
}

async fn mint_login(
    relay: &RelayServer,
    data_dir: &Path,
    identity: &DeviceIdentity,
    kind: ConnectDeviceKind,
    machine_name: Option<&str>,
    subject: &str,
) -> (ConnectClient, String, String) {
    let public = identity.public();
    let (user, device) = relay
        .state
        .store
        .complete_login(
            "test",
            "https://idp.test",
            subject,
            Some(&format!("{subject}@example.test")),
            true,
            Some("Bench User"),
            None,
            json!({"sub": subject}),
            NewDevice {
                kind,
                name: format!("{} device", kind.as_str()),
                proof_public_key: public.signing_public.to_vec(),
                noise_static_public_key: Some(public.noise_public.to_vec()),
                platform: Some("linux".to_string()),
                machine_name: machine_name.map(ToOwned::to_owned),
            },
        )
        .await
        .expect("complete login");
    let issued = relay
        .state
        .store
        .issue_session(
            &relay.state.keystore,
            &relay.state.config,
            user.id,
            device.id,
            None,
            None,
        )
        .await
        .expect("issue session");
    let machine_id = device
        .machine_id
        .map(|id| id.to_string())
        .unwrap_or_default();
    let credentials = Credentials {
        sign_in_id: format!("bench-{}", hex::encode(rand::random::<[u8; 8]>())),
        connect_url: relay.base_url.clone(),
        user_id: user.id.to_string(),
        device_id: device.id.to_string(),
        machine_id: machine_id.clone(),
        access_token: issued.tokens.access_token,
        refresh_token: issued.tokens.refresh_token,
        expires_at: Utc::now().timestamp() + issued.tokens.expires_in,
        token_type: issued.tokens.token_type,
    };
    credentials.save(data_dir).expect("save credentials");
    let client = ConnectClient::new(
        data_dir,
        identity.clone(),
        ProofKey::ephemeral(identity.clone()),
    )
    .expect("connect client");
    (client, device.id.to_string(), machine_id)
}

struct ProxiedRelayConnector {
    client: Arc<ConnectClient>,
    proxy_addr: SocketAddr,
    machine_id: String,
    device_id: String,
}

#[async_trait::async_trait]
impl RelayConnector for ProxiedRelayConnector {
    async fn connect(
        &self,
        request: RelayRequest,
    ) -> Result<Box<dyn rein_transport::relay::RelayLink>, RelayError> {
        let raw_url = self
            .client
            .relay_websocket_url()
            .await
            .map_err(|error| RelayError::Rejected(error.to_string()))?;
        let mut url = url::Url::parse(&raw_url).expect("parse relay url");
        url.set_host(Some("127.0.0.1")).unwrap();
        url.set_port(Some(self.proxy_addr.port())).unwrap();
        let (socket, _) = tokio_tungstenite::connect_async_with_config(url.as_str(), None, true)
            .await
            .map_err(|error| RelayError::Unreachable(error.to_string()))?;
        let (sink, stream) = socket.split();
        let conn_id = hex::encode(request.session_id);
        let open = RelayOpen {
            machine_id: self.machine_id.clone(),
            device_id: Some(self.device_id.clone()),
            service: RelayService::Secure,
        };
        let frame = RelayFrame {
            conn_id: conn_id.clone(),
            kind: RelayFrameKind::Open,
            payload: serde_json::to_vec(&open).unwrap(),
        };
        let mut link = BenchRelayLink {
            sink,
            stream,
            conn_id,
            session_id: request.session_id,
        };
        link.write(&frame).await?;
        Ok(Box::new(link))
    }
}

struct BenchRelayLink {
    sink: futures::stream::SplitSink<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
        Message,
    >,
    stream: futures::stream::SplitStream<
        tokio_tungstenite::WebSocketStream<
            tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
        >,
    >,
    conn_id: String,
    session_id: [u8; SESSION_ID_LEN],
}

impl BenchRelayLink {
    async fn write(&mut self, frame: &RelayFrame) -> Result<(), RelayError> {
        let text = serde_json::to_string(frame).unwrap();
        self.sink
            .send(Message::Text(text.into()))
            .await
            .map_err(|error| RelayError::Unreachable(error.to_string()))
    }
}

#[async_trait::async_trait]
impl rein_transport::relay::RelayLink for BenchRelayLink {
    async fn send(&mut self, frame: WireRelayFrame) -> Result<(), RelayError> {
        let frame = match frame {
            WireRelayFrame::Register { .. } => return Ok(()),
            WireRelayFrame::Data { packet, .. } => RelayFrame::data(self.conn_id.clone(), packet),
            WireRelayFrame::Close { .. } => RelayFrame::close(self.conn_id.clone()),
        };
        self.write(&frame).await
    }

    async fn recv(&mut self) -> Result<Option<WireRelayFrame>, RelayError> {
        loop {
            let message = self.stream.next().await.ok_or(RelayError::Closed)?;
            let text = match message.map_err(|error| RelayError::Unreachable(error.to_string()))? {
                Message::Text(text) => text,
                Message::Close(Some(frame))
                    if u16::from(frame.code) == rein_protocol::RELAY_RESTART_CLOSE_CODE =>
                {
                    return Err(RelayError::Restarting);
                }
                Message::Close(_) => return Ok(None),
                _ => continue,
            };
            let Ok(event) = serde_json::from_str::<RelayServerEvent>(&text) else {
                continue;
            };
            match event {
                RelayServerEvent::Frame { frame } if frame.conn_id != self.conn_id => continue,
                RelayServerEvent::Frame { frame } => match frame.kind {
                    RelayFrameKind::Data => {
                        return Ok(Some(WireRelayFrame::Data {
                            session_id: self.session_id,
                            packet: frame.payload,
                        }));
                    }
                    RelayFrameKind::Close => {
                        return Ok(Some(WireRelayFrame::Close {
                            session_id: self.session_id,
                            code: frame.payload.first().copied().unwrap_or(0),
                        }));
                    }
                    _ => continue,
                },
                RelayServerEvent::Error { conn_id, .. }
                    if conn_id.as_deref().is_some_and(|id| id != self.conn_id) =>
                {
                    continue;
                }
                RelayServerEvent::Error { error, .. } => {
                    return Err(RelayError::Rejected(format!(
                        "{}: {}",
                        error.code, error.message
                    )));
                }
                _ => continue,
            }
        }
    }

    async fn close(&mut self) -> Result<(), RelayError> {
        self.write(&RelayFrame::close(self.conn_id.clone())).await
    }
}

#[tokio::test]
#[ignore]
async fn t2_relay_connect_timing() {
    let Ok(db_url) = std::env::var("REIN_TEST_DATABASE_URL") else {
        println!("SKIP T2_relay: REIN_TEST_DATABASE_URL is not set");
        return;
    };
    let relay_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind relay listener");
    let relay_addr = relay_listener.local_addr().expect("relay addr");
    let proxy_0 = DelayProxy::start(relay_addr, Duration::from_millis(0)).await;
    let proxy_50 = DelayProxy::start(relay_addr, Duration::from_millis(50)).await;
    let aliases = vec![
        format!("http://{}", proxy_0.addr),
        format!("http://{}", proxy_50.addr),
    ];
    let relay = RelayServer::start_with_listener(
        relay_listener,
        &db_url,
        random_b64(32),
        random_b64(32),
        aliases,
    )
    .await;
    let daemon_dir = tempfile::tempdir().expect("daemon dir");
    let client_dir = tempfile::tempdir().expect("client dir");

    let daemon_id = load_or_create(&FileKeyStore::new(
        daemon_dir.path().join("transport-identity"),
    ))
    .expect("daemon id");
    let client_id = DeviceIdentity::generate().expect("client id");
    let subject = format!("bench-t2-{}", hex::encode(rand::random::<[u8; 8]>()));

    let (_daemon_connect, _daemon_dev_id, machine_id) = mint_login(
        &relay,
        daemon_dir.path(),
        &daemon_id,
        ConnectDeviceKind::Daemon,
        Some("bench-host"),
        &subject,
    )
    .await;
    let (client_connect, client_dev_id, _) = mint_login(
        &relay,
        client_dir.path(),
        &client_id,
        ConnectDeviceKind::Desktop,
        None,
        &subject,
    )
    .await;
    let client_connect = Arc::new(client_connect);

    // Start daemon (connects to relay and receives account_trusted snapshot).
    let daemon =
        RunningDaemon::start(daemon_dir.path(), "127.0.0.1:0".parse().unwrap(), None).await;
    // Wait until daemon is online on the relay and has its snapshot.
    let wait_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let machines = client_connect.machines().await.unwrap_or_default();
        if machines.iter().any(|m| m.id == machine_id && m.online) {
            break;
        }
        assert!(
            Instant::now() < wait_deadline,
            "daemon did not come online on relay"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    // Wait until the daemon's background account-device sync has admitted this
    // client key before starting the timed loop (a fast daemon registers on the
    // relay slightly before `/v1/devices` populates its allowlist).
    let warmup_proxy = DelayProxy::start(relay.addr, Duration::ZERO).await;
    let warmup_connector = Arc::new(ProxiedRelayConnector {
        client: Arc::clone(&client_connect),
        proxy_addr: warmup_proxy.addr,
        machine_id: machine_id.clone(),
        device_id: client_dev_id.clone(),
    });
    let allowlist_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let mut sid = [0u8; SESSION_ID_LEN];
        rand::fill(&mut sid);
        let cfg = EngineConfig::new(sid, client_id.clone(), daemon.daemon_pub);
        let path = ClientPath::relay(
            Arc::clone(&warmup_connector) as Arc<dyn RelayConnector>,
            "relay",
            None,
        );
        let mut probe =
            Client::connect(ClientConfig::new(cfg, vec![path])).expect("warmup relay connect");
        let mut admitted = false;
        let step_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while let Ok(Some(event)) = tokio::time::timeout_at(step_deadline, probe.recv()).await {
            match event {
                ClientEvent::Established(_) => {
                    admitted = true;
                    break;
                }
                ClientEvent::Closed { .. } => break,
                _ => {}
            }
        }
        probe.close().await;
        if admitted {
            break;
        }
        assert!(
            Instant::now() < allowlist_deadline,
            "daemon did not admit account client on relay"
        );
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    warmup_proxy.stop().await;

    let runs = bench_runs();
    for (one_way_ms, proxy) in [(0u64, proxy_0), (50u64, proxy_50)] {
        // Route POST /v1/relay/token through `proxy` so the URL mint RTT is
        // honestly included in the relay connect measurement.
        let proxied_client = Arc::new(proxied_connect_client(
            client_dir.path(),
            proxy.addr,
            &client_id,
        ));
        let connector = Arc::new(ProxiedRelayConnector {
            client: proxied_client,
            proxy_addr: proxy.addr,
            machine_id: machine_id.clone(),
            device_id: client_dev_id.clone(),
        });
        let mut samples = Vec::with_capacity(runs);

        for _ in 0..runs {
            let mut session_id = [0u8; SESSION_ID_LEN];
            rand::fill(&mut session_id);
            let cfg = EngineConfig::new(session_id, client_id.clone(), daemon.daemon_pub);
            let path = ClientPath::relay(
                Arc::clone(&connector) as Arc<dyn RelayConnector>,
                "relay",
                None,
            );

            let t0 = Instant::now();
            let mut client =
                Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect via relay");
            let _ = wait_established(&mut client).await;
            run_app_handshake_and_list(&mut client).await;
            samples.push(t0.elapsed().as_secs_f64() * 1000.0);
            client.close().await;
        }

        summarize(&format!("T2_relay_oneway_{one_way_ms}ms"), &samples);
        proxy.stop().await;
    }

    daemon.stop().await;
    relay.stop().await;
}

#[tokio::test]
#[ignore]
async fn t3c_relay_restart_timing() {
    let Ok(db_url) = std::env::var("REIN_TEST_DATABASE_URL") else {
        println!("SKIP T3c_relay_restart: REIN_TEST_DATABASE_URL is not set");
        return;
    };
    let relay_listener = TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind relay listener");
    let relay_addr = relay_listener.local_addr().expect("relay addr");
    let proxy = DelayProxy::start(relay_addr, Duration::from_millis(50)).await;
    let aliases = vec![format!("http://{}", proxy.addr)];
    let mut relay = RelayServer::start_with_listener(
        relay_listener,
        &db_url,
        random_b64(32),
        random_b64(32),
        aliases.clone(),
    )
    .await;
    let daemon_dir = tempfile::tempdir().expect("daemon dir");
    let client_dir = tempfile::tempdir().expect("client dir");

    let daemon_id = load_or_create(&FileKeyStore::new(
        daemon_dir.path().join("transport-identity"),
    ))
    .expect("daemon id");
    let client_id = DeviceIdentity::generate().expect("client id");
    let subject = format!("bench-t3c-{}", hex::encode(rand::random::<[u8; 8]>()));

    let (_daemon_connect, _daemon_dev_id, machine_id) = mint_login(
        &relay,
        daemon_dir.path(),
        &daemon_id,
        ConnectDeviceKind::Daemon,
        Some("bench-host-t3c"),
        &subject,
    )
    .await;
    let (client_connect, client_dev_id, _) = mint_login(
        &relay,
        client_dir.path(),
        &client_id,
        ConnectDeviceKind::Desktop,
        None,
        &subject,
    )
    .await;
    let client_connect = Arc::new(client_connect);
    let proxied_client = Arc::new(proxied_connect_client(
        client_dir.path(),
        proxy.addr,
        &client_id,
    ));

    let runs = bench_runs().min(10);
    let connector = Arc::new(ProxiedRelayConnector {
        client: proxied_client,
        proxy_addr: proxy.addr,
        machine_id: machine_id.clone(),
        device_id: client_dev_id.clone(),
    });

    let mut samples = Vec::with_capacity(runs);
    for run in 0..runs {
        // Fresh daemon + client per run so each sample measures an independent
        // relay restart rather than consecutive crash-loop restarts inside the
        // daemon's 30s STABLE_AFTER window.
        let daemon =
            RunningDaemon::start(daemon_dir.path(), "127.0.0.1:0".parse().unwrap(), None).await;
        let wait_deadline = Instant::now() + Duration::from_secs(10);
        loop {
            let machines = client_connect.machines().await.unwrap_or_default();
            if machines.iter().any(|m| m.id == machine_id && m.online) {
                break;
            }
            assert!(
                Instant::now() < wait_deadline,
                "daemon did not come online on relay"
            );
            tokio::time::sleep(Duration::from_millis(25)).await;
        }

        let mut session_id = [0u8; SESSION_ID_LEN];
        rand::fill(&mut session_id);
        let cfg = EngineConfig::new(session_id, client_id.clone(), daemon.daemon_pub);
        let path = ClientPath::relay(
            Arc::clone(&connector) as Arc<dyn RelayConnector>,
            "relay",
            None,
        );
        let mut client =
            Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect via relay");
        let _ = wait_established(&mut client).await;
        run_app_handshake_and_list(&mut client).await;

        // Trigger graceful relay restart (1012 relay_restarting) and bring relay back immediately
        // with the same signing keys/KEK as a real restart.
        let kek = relay.kek.clone();
        let signing_key = relay.signing_key.clone();
        let t0 = Instant::now();
        relay.graceful_stop().await;
        relay = RelayServer::start_with_keys_and_aliases(
            relay_addr,
            &db_url,
            kek,
            signing_key,
            aliases.clone(),
        )
        .await;

        let req_id = 100 + run as u64;
        client
            .send(encode_frame(
                req_id,
                ClientRequest::ListThreads {
                    filter: Default::default(),
                },
            ))
            .await
            .expect("send across relay restart");
        let resp = recv_response(&mut client, req_id).await;
        assert!(matches!(resp, ResponseBody::Threads { .. }));
        samples.push(t0.elapsed().as_secs_f64() * 1000.0);

        client.close().await;
        daemon.stop().await;
    }

    summarize("T3c_relay_restart_oneway_50ms", &samples);
    proxy.stop().await;
    relay.stop().await;
}

// ---------------------------------------------------------------------------
// T4: Desktop local cold start & warm start (reproducing apps/desktop daemon.rs)
// ---------------------------------------------------------------------------

fn free_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind ephemeral port");
    listener.local_addr().unwrap().port()
}

fn check_health_sync(port: u16, timeout: Duration) -> bool {
    let address = SocketAddr::from(([127, 0, 0, 1], port));
    let Ok(mut stream) = TcpStream::connect_timeout(&address, timeout) else {
        return false;
    };
    let _ = stream.set_read_timeout(Some(timeout));
    let _ = stream.set_write_timeout(Some(timeout));
    let request =
        format!("GET /healthz HTTP/1.1\r\nHost: 127.0.0.1:{port}\r\nConnection: close\r\n\r\n");
    if stream.write_all(request.as_bytes()).is_err() {
        return false;
    }
    let mut buffer = [0u8; 32];
    match stream.read(&mut buffer) {
        Ok(read) if read > 0 => {
            let head = String::from_utf8_lossy(&buffer[..read]);
            head.starts_with("HTTP/1.1 200") || head.starts_with("HTTP/1.0 200")
        }
        _ => false,
    }
}

async fn ws_hello_subscribe_list(port: u16, token: &str) {
    let url = format!("ws://127.0.0.1:{port}/ws?token={token}");
    let (mut socket, _) = tokio_tungstenite::connect_async_with_config(&url, None, true)
        .await
        .expect("connect local ws");

    let frames = [
        ClientFrame {
            id: 1,
            body: ClientRequest::Hello {
                protocol_version: PROTOCOL_VERSION,
                device: test_device(),
            },
        },
        ClientFrame {
            id: 2,
            body: ClientRequest::Subscribe {
                watch_damaged_threads: None,
                since_boot_id: None,
                topics: vec![Topic::All],
                since_seq: None,
                accepts_snapshot: true,
                thread_ids: None,
            },
        },
        ClientFrame {
            id: 3,
            body: ClientRequest::ListThreads {
                filter: Default::default(),
            },
        },
    ];
    for frame in frames {
        let text = serde_json::to_string(&frame).unwrap();
        socket.send(Message::Text(text.into())).await.unwrap();
    }
    let mut got = [false; 3];
    while got.iter().any(|done| !*done) {
        let msg = socket.next().await.unwrap().unwrap();
        if let Message::Text(text) = msg
            && let Ok(ServerFrame::Response { id, result }) =
                serde_json::from_str::<ServerFrame>(&text)
        {
            let _ = result.expect("ok response");
            if (1..=3).contains(&id) {
                got[(id - 1) as usize] = true;
            }
        }
    }
    let _ = socket.close(None).await;
}

#[tokio::test]
#[ignore]
async fn t4_desktop_local_start_timing() {
    use std::io::{BufRead, BufReader};

    let reind = env!("CARGO_BIN_EXE_reind");
    let runs = bench_runs().min(10);
    let mut cold_samples = Vec::with_capacity(runs);
    let mut warm_samples = Vec::with_capacity(runs);

    for _ in 0..runs {
        let dir = tempfile::tempdir().expect("tempdir");
        let port = free_port();
        let bind = format!("127.0.0.1:{port}");

        // --- Cold start: reproduces updated apps/desktop/src-tauri/src/daemon.rs ---
        // 1. Single startup probe (NotListening -> spawn immediately)
        // 2. Spawn `reind serve` with REIN_DESKTOP_CONTROL=stdio
        // 3. Wait for `ToShell::Ready` on stdout (zero 150ms polling lag)
        // 4. Read `<data_dir>/access_token` directly from disk
        // 5. Connect /ws?token=... and pipeline Hello + Subscribe + ListThreads
        let t0 = Instant::now();
        let _ = check_health_sync(port, Duration::from_millis(800));

        let mut child = Command::new(reind)
            .args([
                "--data-dir",
                dir.path().to_str().unwrap(),
                "--bind",
                &bind,
                "--tailscale",
                "off",
                "serve",
            ])
            .env("REIN_DESKTOP_CONTROL", "stdio")
            .stdin(Stdio::piped())
            .stdout(Stdio::piped())
            .stderr(Stdio::null())
            .spawn()
            .expect("spawn reind serve");

        let stdout = child.stdout.take().expect("piped stdout");
        let ready = tokio::task::spawn_blocking(move || {
            let mut reader = BufReader::new(stdout);
            let mut line = String::new();
            let prefix = rein_daemon::host_update::desktop::CONTROL_PREFIX;
            loop {
                line.clear();
                let n = reader.read_line(&mut line).expect("read stdout");
                assert!(n > 0, "reind exited before emitting ToShell::Ready");
                if let Some(json) = line.trim_end_matches(['\r', '\n']).strip_prefix(prefix)
                    && let Ok(rein_daemon::host_update::desktop::ToShell::Ready {
                        port: ready_port,
                        ..
                    }) = serde_json::from_str::<rein_daemon::host_update::desktop::ToShell>(json)
                {
                    return ready_port;
                }
            }
        });
        let ready_port = tokio::time::timeout(Duration::from_secs(15), ready)
            .await
            .expect("timed out waiting for ToShell::Ready")
            .expect("stdout reader join");
        assert_eq!(ready_port, port);

        let token = std::fs::read_to_string(dir.path().join("access_token"))
            .expect("read access_token directly")
            .trim()
            .to_owned();
        assert!(!token.is_empty(), "empty token");
        ws_hello_subscribe_list(port, &token).await;
        cold_samples.push(t0.elapsed().as_secs_f64() * 1000.0);

        // --- Warm start: daemon already running ---
        // 1. Single startup probe (AlreadyHealthy -> skip duplicate check)
        // 2. Read `<data_dir>/access_token` directly from disk
        // 3. Connect /ws?token=... and pipeline Hello + Subscribe + ListThreads
        let t_warm = Instant::now();
        assert!(check_health_sync(port, Duration::from_millis(800)));
        let token = std::fs::read_to_string(dir.path().join("access_token"))
            .expect("read access_token directly")
            .trim()
            .to_owned();
        ws_hello_subscribe_list(port, &token).await;
        warm_samples.push(t_warm.elapsed().as_secs_f64() * 1000.0);

        let _ = child.kill();
        let _ = child.wait();
    }

    summarize("T4_desktop_cold_start", &cold_samples);
    summarize("T4_desktop_warm_start", &warm_samples);
}
