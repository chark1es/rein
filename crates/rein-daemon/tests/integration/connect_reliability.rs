//! Failure-injection reliability tests for host connect & reconnect (ADR-178).
//!
//! Direct, half-open, daemon-restart, slow-link, invalid-token, upgrade-header
//! fallback, and concurrent-client tests run by default with no external
//! services. Relay restart and computer-offline tests are `#[ignore]`d and run
//! against Postgres (`REIN_TEST_DATABASE_URL`) with `connect_reliability:: --
//! --ignored --test-threads=1`. Keep the filter: other ignored tests in this
//! program spend tokens.

use std::collections::{BTreeSet, VecDeque};
use std::net::SocketAddr;
use std::path::Path;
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
use rein_transport::engine::{EngineConfig, SESSION_EXPIRED_REASON};
use rein_transport::keys::{DeviceIdentity, FileKeyStore, load_or_create};
use rein_transport::relay::{
    RelayConnector, RelayError, RelayFrame as WireRelayFrame, RelayRequest,
};
use rein_transport::server::{SecureOptions, SecureService};
use rein_transport::session::AppFrame;
use rein_transport::wire::{HANDSHAKE_UPGRADE_HEADER, SESSION_ID_LEN};
use serde_json::json;
use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;
use tokio::sync::{Notify, oneshot};
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{HeaderName, HeaderValue};

struct AbortOnDrop(JoinHandle<()>);
impl Drop for AbortOnDrop {
    fn drop(&mut self) {
        self.0.abort();
    }
}

type FaultConn = (JoinHandle<()>, Arc<std::sync::atomic::AtomicBool>);
type DelayQueue = Arc<Mutex<VecDeque<(Instant, Vec<u8>)>>>;

/// Ordered TCP fault-injection proxy supporting latency, instant drop, and
/// selective half-open freeze of existing connections only.
struct FaultProxy {
    addr: SocketAddr,
    connections: Arc<Mutex<Vec<FaultConn>>>,
    accept_task: JoinHandle<()>,
}

impl FaultProxy {
    async fn start(upstream: SocketAddr, one_way: Duration) -> Self {
        let listener = TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind fault proxy");
        let addr = listener.local_addr().expect("proxy addr");
        let connections: Arc<Mutex<Vec<FaultConn>>> = Arc::new(Mutex::new(Vec::new()));
        let conns = Arc::clone(&connections);

        let accept_task = tokio::spawn(async move {
            loop {
                let Ok((client, _)) = listener.accept().await else {
                    break;
                };
                let _ = client.set_nodelay(true);
                let conns_inner = Arc::clone(&conns);
                let conn_frozen = Arc::new(std::sync::atomic::AtomicBool::new(false));
                let frozen_flag = Arc::clone(&conn_frozen);
                let handle = tokio::spawn(async move {
                    if !one_way.is_zero() {
                        tokio::time::sleep(one_way * 2).await;
                    }
                    let Ok(server) = tokio::net::TcpStream::connect(upstream).await else {
                        return;
                    };
                    let _ = server.set_nodelay(true);
                    let (cr, cw) = client.into_split();
                    let (sr, sw) = server.into_split();
                    let f1 = Arc::clone(&frozen_flag);
                    let f2 = Arc::clone(&frozen_flag);
                    let mut c2s = AbortOnDrop(tokio::spawn(forward_delayed(cr, sw, one_way, f1)));
                    let mut s2c = AbortOnDrop(tokio::spawn(forward_delayed(sr, cw, one_way, f2)));
                    let _ = tokio::join!(&mut c2s.0, &mut s2c.0);
                });
                let mut guard = conns_inner.lock().unwrap();
                guard.retain(|(h, _)| !h.is_finished());
                guard.push((handle, conn_frozen));
            }
        });

        Self {
            addr,
            connections,
            accept_task,
        }
    }

    fn drop_all(&self) {
        let mut guard = self.connections.lock().unwrap();
        for (handle, _) in guard.drain(..) {
            handle.abort();
        }
    }

    /// Freezes only currently open connections (half-open blackhole) while
    /// allowing future redial connections to pass cleanly.
    fn freeze_existing(&self) {
        let guard = self.connections.lock().unwrap();
        for (_, frozen) in guard.iter() {
            frozen.store(true, std::sync::atomic::Ordering::SeqCst);
        }
    }

    async fn stop(self) {
        self.accept_task.abort();
        self.drop_all();
    }
}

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
    tokio::time::sleep(delay + Duration::from_millis(5)).await;
}

struct RunningDaemon {
    addr: SocketAddr,
    daemon_pub: [u8; 32],
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
}

impl RunningDaemon {
    async fn start(data_dir: &Path, bind_addr: SocketAddr, allowed_clients: &[[u8; 32]]) -> Self {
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

        if !allowed_clients.is_empty() {
            let service = Arc::new(SecureService::new(SecureOptions::new(daemon_identity)));
            let registry = Arc::new(rein_daemon::remote::DeviceRegistry::open(
                data_dir.join("devices.json"),
            ));
            for client_pub in allowed_clients {
                service.allow(*client_pub);
                registry.arm_direct(vec![PairScope::View, PairScope::Approve]);
                registry
                    .complete_direct(*client_pub)
                    .expect("admit direct client");
            }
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

fn test_device(name: &str) -> DeviceInfo {
    DeviceInfo {
        device_id: format!("rel-{name}").into(),
        name: name.into(),
        platform: "linux".into(),
        app_version: "2.7.0".into(),
    }
}

fn encode_frame(id: u64, body: ClientRequest) -> AppFrame {
    let text = serde_json::to_string(&ClientFrame { id, body }).expect("serialize frame");
    AppFrame::text(text)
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

async fn bootstrap_pipelined(client: &mut Client, name: &str) {
    client
        .send(encode_frame(
            1,
            ClientRequest::Hello {
                protocol_version: PROTOCOL_VERSION,
                device: test_device(name),
            },
        ))
        .await
        .expect("send hello");
    client
        .send(encode_frame(
            2,
            ClientRequest::Subscribe {
                watch_damaged_threads: None,
                since_boot_id: None,
                topics: vec![Topic::All],
                since_seq: None,
                accepts_snapshot: true,
                thread_ids: None,
            },
        ))
        .await
        .expect("send subscribe");
    client
        .send(encode_frame(
            3,
            ClientRequest::ListThreads {
                filter: Default::default(),
            },
        ))
        .await
        .expect("send list");

    let mut seen = BTreeSet::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(15);
    while seen.len() < 3 {
        let event = tokio::time::timeout_at(deadline, client.recv())
            .await
            .expect("timed out waiting for bootstrap")
            .expect("client closed");
        match event {
            ClientEvent::Frame(frame) if !frame.binary => {
                let text = String::from_utf8_lossy(&frame.payload);
                if let Ok(ServerFrame::Response { id, result }) =
                    serde_json::from_str::<ServerFrame>(&text)
                {
                    let _ = result.expect("ok response");
                    if (1..=3).contains(&id) {
                        assert!(seen.insert(id), "duplicate bootstrap response id {id}");
                    }
                }
            }
            ClientEvent::Closed { reason } => panic!("closed during bootstrap: {reason}"),
            _ => {}
        }
    }
}

async fn recv_response(client: &mut Client, expected_id: u64, timeout: Duration) -> ResponseBody {
    let deadline = tokio::time::Instant::now() + timeout;
    loop {
        let event = tokio::time::timeout_at(deadline, client.recv())
            .await
            .expect("timed out waiting for rpc response")
            .expect("client closed");
        match event {
            ClientEvent::Frame(frame) if !frame.binary => {
                let text = String::from_utf8_lossy(&frame.payload);
                if let Ok(ServerFrame::Response { id, result }) =
                    serde_json::from_str::<ServerFrame>(&text)
                    && id == expected_id
                {
                    return result.expect("daemon returned error response");
                }
            }
            ClientEvent::Closed { reason } => panic!("closed waiting for {expected_id}: {reason}"),
            _ => {}
        }
    }
}

#[tokio::test]
async fn direct_socket_drop_recovers_without_lost_or_duplicated_frames() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client_id = DeviceIdentity::generate().expect("client id");
    let daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        &[client_id.public().noise_public],
    )
    .await;
    let proxy = FaultProxy::start(daemon.addr, Duration::from_millis(50)).await;

    let mut sid = [0u8; SESSION_ID_LEN];
    rand::fill(&mut sid);
    let cfg = EngineConfig::new(sid, client_id, daemon.daemon_pub);
    let path = ClientPath::websocket(
        TransportPathKind::Direct,
        format!("ws://{}/secure", proxy.addr),
    );
    let mut client = Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect");
    let _ = wait_established(&mut client).await;
    bootstrap_pipelined(&mut client, "drop").await;

    // Send 5 requests, drop the socket mid-flight, then send 5 more.
    for id in 10u64..15 {
        client
            .send(encode_frame(
                id,
                ClientRequest::ListThreads {
                    filter: Default::default(),
                },
            ))
            .await
            .expect("send pre-drop");
    }
    proxy.drop_all();
    for id in 15u64..20 {
        client
            .send(encode_frame(
                id,
                ClientRequest::ListThreads {
                    filter: Default::default(),
                },
            ))
            .await
            .expect("send post-drop");
    }

    let mut received = BTreeSet::new();
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    while received.len() < 10 {
        let event = tokio::time::timeout_at(deadline, client.recv())
            .await
            .expect("timed out draining responses after socket drop")
            .expect("client closed");
        match event {
            ClientEvent::Frame(frame) if !frame.binary => {
                let text = String::from_utf8_lossy(&frame.payload);
                if let Ok(ServerFrame::Response { id, result }) =
                    serde_json::from_str::<ServerFrame>(&text)
                    && (10..20).contains(&id)
                {
                    assert!(matches!(result.expect("ok"), ResponseBody::Threads { .. }));
                    assert!(received.insert(id), "duplicate response for request {id}");
                }
            }
            ClientEvent::Closed { reason } => panic!("unexpected close after drop: {reason}"),
            _ => {}
        }
    }
    assert_eq!(received.len(), 10);
    client.close().await;
    proxy.stop().await;
    daemon.stop().await;
}

#[tokio::test]
async fn half_open_socket_recovers_and_old_path_never_steals_frames() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client_id = DeviceIdentity::generate().expect("client id");
    let daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        &[client_id.public().noise_public],
    )
    .await;
    let proxy = FaultProxy::start(daemon.addr, Duration::from_millis(50)).await;

    let mut sid = [0u8; SESSION_ID_LEN];
    rand::fill(&mut sid);
    let cfg = EngineConfig::new(sid, client_id, daemon.daemon_pub);
    let path = ClientPath::websocket(
        TransportPathKind::Direct,
        format!("ws://{}/secure", proxy.addr),
    );
    let mut client = Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect");
    let _ = wait_established(&mut client).await;
    bootstrap_pipelined(&mut client, "half-open").await;

    // Freeze only the existing TCP connection (half-open blackhole): the daemon
    // still sees the old socket as open while the client times out and redials.
    let t0 = Instant::now();
    proxy.freeze_existing();
    client
        .send(encode_frame(
            42,
            ClientRequest::ListThreads {
                filter: Default::default(),
            },
        ))
        .await
        .expect("send over frozen socket");

    let body = recv_response(&mut client, 42, Duration::from_secs(6)).await;
    assert!(matches!(body, ResponseBody::Threads { .. }));
    let elapsed = t0.elapsed();
    // Must recover promptly (~1.8s), well below the old 5s path-theft stall.
    assert!(
        elapsed < Duration::from_secs(4),
        "half-open recovery took too long: {elapsed:?}"
    );

    // Follow-up request must also stay on the live resumed path.
    client
        .send(encode_frame(
            43,
            ClientRequest::ListThreads {
                filter: Default::default(),
            },
        ))
        .await
        .expect("send follow-up");
    let body2 = recv_response(&mut client, 43, Duration::from_secs(3)).await;
    assert!(matches!(body2, ResponseBody::Threads { .. }));

    client.close().await;
    proxy.stop().await;
    daemon.stop().await;
}

#[tokio::test]
async fn daemon_restart_recovers_via_session_expired_fresh_session() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client_id = DeviceIdentity::generate().expect("client id");
    let daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        &[client_id.public().noise_public],
    )
    .await;
    let addr = daemon.addr;
    let daemon_pub = daemon.daemon_pub;
    let proxy = FaultProxy::start(addr, Duration::from_millis(20)).await;

    let mut sid = [0u8; SESSION_ID_LEN];
    rand::fill(&mut sid);
    let cfg = EngineConfig::new(sid, client_id.clone(), daemon_pub);
    let path = ClientPath::websocket(
        TransportPathKind::Direct,
        format!("ws://{}/secure", proxy.addr),
    );
    let mut client = Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect");
    let _ = wait_established(&mut client).await;
    bootstrap_pipelined(&mut client, "restart").await;

    // Simulate OS process exit: stop listener, close active sockets, and
    // restart a fresh daemon on the same data directory and port.
    daemon.stop().await;
    proxy.drop_all();
    let daemon2 = RunningDaemon::start(dir.path(), addr, &[client_id.public().noise_public]).await;

    // Existing client must fail cleanly with SessionExpired (never hang).
    let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
    let close_reason = loop {
        match tokio::time::timeout_at(deadline, client.recv()).await {
            Ok(Some(ClientEvent::Closed { reason })) => break reason,
            Ok(Some(_)) => {}
            other => panic!("expected clean SessionExpired close, got {other:?}"),
        }
    };
    assert_eq!(close_reason, SESSION_EXPIRED_REASON);

    // Fresh session establishes and answers immediately.
    let mut sid2 = [0u8; SESSION_ID_LEN];
    rand::fill(&mut sid2);
    let cfg2 = EngineConfig::new(sid2, client_id, daemon_pub);
    let path2 = ClientPath::websocket(
        TransportPathKind::Direct,
        format!("ws://{}/secure", proxy.addr),
    );
    let mut client2 = Client::connect(ClientConfig::new(cfg2, vec![path2])).expect("reconnect");
    let _ = wait_established(&mut client2).await;
    bootstrap_pipelined(&mut client2, "restart-2").await;

    client2.close().await;
    proxy.stop().await;
    daemon2.stop().await;
}

#[tokio::test]
async fn slow_link_500ms_rtt_does_not_hang_or_false_fail() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client_id = DeviceIdentity::generate().expect("client id");
    let daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        &[client_id.public().noise_public],
    )
    .await;
    // 250ms one-way = 500ms RTT.
    let proxy = FaultProxy::start(daemon.addr, Duration::from_millis(250)).await;

    let mut sid = [0u8; SESSION_ID_LEN];
    rand::fill(&mut sid);
    let cfg = EngineConfig::new(sid, client_id, daemon.daemon_pub);
    let path = ClientPath::websocket(
        TransportPathKind::Relay,
        format!("ws://{}/secure", proxy.addr),
    );
    let mut client = Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect slow");
    let _ = wait_established(&mut client).await;
    bootstrap_pipelined(&mut client, "slow").await;

    client
        .send(encode_frame(
            99,
            ClientRequest::ListThreads {
                filter: Default::default(),
            },
        ))
        .await
        .expect("send rpc");
    let body = recv_response(&mut client, 99, Duration::from_secs(6)).await;
    assert!(matches!(body, ResponseBody::Threads { .. }));

    client.close().await;
    proxy.stop().await;
    daemon.stop().await;
}

#[tokio::test]
async fn invalid_ws_token_and_stale_resume_ticket_reject_cleanly() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client_id = DeviceIdentity::generate().expect("client id");
    let daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        &[client_id.public().noise_public],
    )
    .await;

    // 1. Plain /ws with wrong bearer token must be rejected with HTTP 401.
    let bad_ws = format!("ws://{}/ws?token=not-the-real-token", daemon.addr);
    let err = tokio_tungstenite::connect_async(&bad_ws)
        .await
        .expect_err("wrong token must be rejected");
    let status = match err {
        tokio_tungstenite::tungstenite::Error::Http(resp) => resp.status().as_u16(),
        other => panic!("expected HTTP error for wrong token, got {other:?}"),
    };
    assert_eq!(status, 401);

    // 2. Stale resume ticket on /secure must close immediately with SESSION_EXPIRED_REASON.
    let mut sid = [0u8; SESSION_ID_LEN];
    rand::fill(&mut sid);
    let mut cfg = EngineConfig::new(sid, client_id, daemon.daemon_pub);
    cfg.resume = Some(rein_transport::session::ResumeTicket {
        session_id: sid,
        token: [0x5a; 32],
    });
    let path = ClientPath::websocket(
        TransportPathKind::Direct,
        format!("ws://{}/secure", daemon.addr),
    );
    let mut client = Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect stale");
    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let reason = loop {
        match tokio::time::timeout_at(deadline, client.recv()).await {
            Ok(Some(ClientEvent::Closed { reason })) => break reason,
            Ok(Some(_)) => {}
            other => panic!("expected SessionExpired close, got {other:?}"),
        }
    };
    assert_eq!(reason, SESSION_EXPIRED_REASON);

    daemon.stop().await;
}

#[tokio::test]
async fn two_concurrent_clients_have_no_crosstalk_or_dropped_frames() {
    let dir = tempfile::tempdir().expect("tempdir");
    let c1_id = DeviceIdentity::generate().expect("c1");
    let c2_id = DeviceIdentity::generate().expect("c2");
    let daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        &[c1_id.public().noise_public, c2_id.public().noise_public],
    )
    .await;

    let run_client = |id: DeviceIdentity, base_req: u64, label: &'static str| {
        let addr = daemon.addr;
        let pubkey = daemon.daemon_pub;
        tokio::spawn(async move {
            let mut sid = [0u8; SESSION_ID_LEN];
            rand::fill(&mut sid);
            let cfg = EngineConfig::new(sid, id, pubkey);
            let path =
                ClientPath::websocket(TransportPathKind::Direct, format!("ws://{addr}/secure"));
            let mut client = Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect");
            let _ = wait_established(&mut client).await;
            bootstrap_pipelined(&mut client, label).await;

            for offset in 0..10u64 {
                client
                    .send(encode_frame(
                        base_req + offset,
                        ClientRequest::ListThreads {
                            filter: Default::default(),
                        },
                    ))
                    .await
                    .expect("send");
            }
            let mut got = BTreeSet::new();
            let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
            while got.len() < 10 {
                let event = tokio::time::timeout_at(deadline, client.recv())
                    .await
                    .expect("timeout")
                    .expect("closed");
                if let ClientEvent::Frame(frame) = event
                    && !frame.binary
                {
                    let text = String::from_utf8_lossy(&frame.payload);
                    if let Ok(ServerFrame::Response { id, result }) =
                        serde_json::from_str::<ServerFrame>(&text)
                    {
                        assert!(
                            (base_req..base_req + 10).contains(&id),
                            "{label} received unexpected request id {id}"
                        );
                        let _ = result.expect("ok");
                        assert!(got.insert(id), "{label} duplicate id {id}");
                    }
                }
            }
            client.close().await;
        })
    };

    let (r1, r2) = tokio::join!(run_client(c1_id, 100, "c1"), run_client(c2_id, 200, "c2"));
    r1.expect("client 1 task");
    r2.expect("client 2 task");
    daemon.stop().await;
}

#[tokio::test]
async fn upgrade_handshake_header_accepted_and_malformed_falls_back() {
    let dir = tempfile::tempdir().expect("tempdir");
    let client_id = DeviceIdentity::generate().expect("client id");
    let daemon = RunningDaemon::start(
        dir.path(),
        "127.0.0.1:0".parse().unwrap(),
        &[client_id.public().noise_public],
    )
    .await;

    // 1. Valid hex-encoded Noise IK msg1 in `x-rein-handshake` -> server echoes `x-rein-handshake: 1`.
    let mut sid = [0u8; SESSION_ID_LEN];
    rand::fill(&mut sid);
    let mut engine = rein_transport::engine::TransportEngine::new(EngineConfig::new(
        sid,
        client_id.clone(),
        daemon.daemon_pub,
    ))
    .expect("engine");
    let path_id = engine.add_path(rein_transport::engine::PathSpec {
        kind: TransportPathKind::Direct,
        endpoint: format!("ws://{}/secure", daemon.addr),
    });
    let msg1 = engine
        .prepare_upgrade_handshake(path_id, 0)
        .expect("prepare msg1");
    let mut req = format!("ws://{}/secure", daemon.addr)
        .into_client_request()
        .expect("request");
    req.headers_mut().insert(
        HeaderName::from_static(HANDSHAKE_UPGRADE_HEADER),
        HeaderValue::from_str(&hex::encode(&msg1)).expect("hex header"),
    );
    let (mut ws, resp) = tokio_tungstenite::connect_async_with_config(req, None, true)
        .await
        .expect("upgrade with header");
    assert_eq!(
        resp.headers()
            .get(HANDSHAKE_UPGRADE_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("1"),
        "daemon must echo x-rein-handshake: 1 when accepting upgrade handshake"
    );
    // Server immediately sends msg2 without needing another frame from us.
    let msg2 = tokio::time::timeout(Duration::from_secs(5), ws.next())
        .await
        .expect("msg2 timeout")
        .expect("stream open")
        .expect("ws msg");
    let Message::Binary(bytes) = msg2 else {
        panic!("expected binary handshake reply, got {msg2:?}");
    };
    let effects = engine.on_packet(path_id, &bytes, 1).expect("read msg2");
    assert!(
        effects
            .iter()
            .any(|e| matches!(e, rein_transport::engine::Effect::Established(_))),
        "1-RTT upgrade handshake must establish immediately on msg2"
    );
    let _ = ws.close(None).await;

    // 2. Malformed header -> daemon omits `x-rein-handshake: 1` and still upgrades cleanly.
    let mut bad_req = format!("ws://{}/secure", daemon.addr)
        .into_client_request()
        .expect("request");
    bad_req.headers_mut().insert(
        HeaderName::from_static(HANDSHAKE_UPGRADE_HEADER),
        HeaderValue::from_static("not-valid-hex!!!"),
    );
    let (mut ws2, resp2) = tokio_tungstenite::connect_async_with_config(bad_req, None, true)
        .await
        .expect("upgrade with malformed header");
    assert!(
        resp2.headers().get(HANDSHAKE_UPGRADE_HEADER).is_none(),
        "daemon must not echo x-rein-handshake: 1 for malformed header"
    );
    let _ = ws2.close(None).await;

    // 3. Browser `/secure?hs=<hex>` path: no custom HTTP header, sends duplicate
    //    binary `msg1` on open (2.7.0 fallback), daemon drops the duplicate and
    //    answers a real `Hello` RPC immediately after `msg2`.
    let mut sid3 = [0u8; SESSION_ID_LEN];
    rand::fill(&mut sid3);
    let mut engine3 = rein_transport::engine::TransportEngine::new(EngineConfig::new(
        sid3,
        client_id.clone(),
        daemon.daemon_pub,
    ))
    .expect("engine3");
    let path3 = engine3.add_path(rein_transport::engine::PathSpec {
        kind: TransportPathKind::Direct,
        endpoint: format!("ws://{}/secure", daemon.addr),
    });
    let msg1_q = engine3
        .prepare_upgrade_handshake(path3, 0)
        .expect("prepare ?hs= msg1");
    let q_url = format!("ws://{}/secure?hs={}", daemon.addr, hex::encode(&msg1_q));
    let (mut ws3, resp3) = tokio_tungstenite::connect_async_with_config(&q_url, None, true)
        .await
        .expect("upgrade with ?hs= query");
    assert_eq!(
        resp3
            .headers()
            .get(HANDSHAKE_UPGRADE_HEADER)
            .and_then(|v| v.to_str().ok()),
        Some("1"),
        "daemon must echo x-rein-handshake: 1 when accepting ?hs= query handshake"
    );
    // Send duplicate binary msg1 just like browser `secure.ts` on `onopen`.
    ws3.send(Message::Binary(msg1_q.into()))
        .await
        .expect("send duplicate fallback msg1");
    let msg2_q = tokio::time::timeout(Duration::from_secs(5), ws3.next())
        .await
        .expect("?hs= msg2 timeout")
        .expect("?hs= stream open")
        .expect("?hs= ws msg");
    let Message::Binary(bytes3) = msg2_q else {
        panic!("expected binary handshake reply on ?hs=, got {msg2_q:?}");
    };
    let effects3 = engine3
        .on_packet(path3, &bytes3, 1)
        .expect("read ?hs= msg2");
    assert!(
        effects3
            .iter()
            .any(|e| matches!(e, rein_transport::engine::Effect::Established(_))),
        "browser ?hs= handshake must establish immediately on msg2"
    );
    for effect in effects3 {
        if let rein_transport::engine::Effect::Send { packet, .. } = effect {
            ws3.send(Message::Binary(packet.into()))
                .await
                .expect("send ack");
        }
    }
    for effect in engine3
        .send(
            encode_frame(
                1,
                ClientRequest::Hello {
                    protocol_version: PROTOCOL_VERSION,
                    device: test_device("browser-hs"),
                },
            ),
            2,
        )
        .expect("send hello over ?hs=")
    {
        if let rein_transport::engine::Effect::Send { packet, .. } = effect {
            ws3.send(Message::Binary(packet.into()))
                .await
                .expect("send hello packet");
        }
    }
    let mut got_hello = false;
    let hello_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    while !got_hello {
        let frame = tokio::time::timeout_at(hello_deadline, ws3.next())
            .await
            .expect("hello reply timeout over ?hs=")
            .expect("ws3 open")
            .expect("ws3 msg");
        if let Message::Binary(data) = frame {
            for eff in engine3
                .on_packet(path3, &data, 3)
                .expect("decrypt hello reply")
            {
                if let rein_transport::engine::Effect::Frame(app) = eff
                    && !app.binary
                    && let Ok(ServerFrame::Response { id: 1, result }) =
                        serde_json::from_str::<ServerFrame>(&String::from_utf8_lossy(&app.payload))
                {
                    assert!(matches!(
                        result.expect("hello ok"),
                        ResponseBody::Hello { .. }
                    ));
                    got_hello = true;
                }
            }
        }
    }
    let _ = ws3.close(None).await;

    // 4. Malformed ?hs= query -> daemon omits `x-rein-handshake: 1` and still upgrades cleanly.
    let (mut ws4, resp4) = tokio_tungstenite::connect_async_with_config(
        &format!("ws://{}/secure?hs=not-valid-hex!!!", daemon.addr),
        None,
        true,
    )
    .await
    .expect("upgrade with malformed ?hs=");
    assert!(
        resp4.headers().get(HANDSHAKE_UPGRADE_HEADER).is_none(),
        "daemon must not echo x-rein-handshake: 1 for malformed ?hs="
    );
    let _ = ws4.close(None).await;

    daemon.stop().await;
}

// ---------------------------------------------------------------------------
// Postgres-backed relay failure-injection tests (run with --ignored)
// ---------------------------------------------------------------------------

struct RelayServer {
    addr: SocketAddr,
    base_url: String,
    state: AppState,
    task: JoinHandle<()>,
}

impl RelayServer {
    async fn start_with_keys(
        bind: SocketAddr,
        database_url: &str,
        kek: String,
        signing_key: String,
    ) -> Self {
        let listener = TcpListener::bind(bind).await.expect("bind relay");
        let addr = listener.local_addr().expect("relay addr");
        let base_url = format!("http://{addr}");
        let mut config = ConnectConfig {
            public_base_url: base_url.clone(),
            database_url: database_url.to_owned(),
            kek,
            signing_key: Some(signing_key),
            allow_insecure: true,
            database_max_connections: 8,
            ..ConnectConfig::default()
        };
        config.rate_limits.per_ip_per_minute = 50_000;
        config.rate_limits.auth_per_minute = 50_000;
        config.rate_limits.pairing_per_hour = 50_000;
        config.rate_limits.relay_connects_per_minute = 50_000;
        config.normalise().expect("normalise relay config");

        let state = build_state(config).await.expect("build connect state");
        let app = connect_router(state.clone());
        let task = tokio::spawn(async move {
            let _ = axum::serve(
                listener,
                app.into_make_service_with_connect_info::<SocketAddr>(),
            )
            .await;
        });
        Self {
            addr,
            base_url,
            state,
            task,
        }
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
            Some("Rel User"),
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
        sign_in_id: format!("rel-{}", hex::encode(rand::random::<[u8; 8]>())),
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

struct DirectRelayConnector {
    client: Arc<ConnectClient>,
    machine_id: String,
    device_id: String,
}

#[async_trait::async_trait]
impl RelayConnector for DirectRelayConnector {
    async fn connect(
        &self,
        request: RelayRequest,
    ) -> Result<Box<dyn rein_transport::relay::RelayLink>, RelayError> {
        let raw_url = self
            .client
            .relay_websocket_url()
            .await
            .map_err(|error| RelayError::Rejected(error.to_string()))?;
        let (socket, _) = tokio_tungstenite::connect_async_with_config(&raw_url, None, true)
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
        let mut link = RelRelayLink {
            sink,
            stream,
            conn_id,
            session_id: request.session_id,
        };
        link.write(&frame).await?;
        Ok(Box::new(link))
    }
}

struct RelRelayLink {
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

impl RelRelayLink {
    async fn write(&mut self, frame: &RelayFrame) -> Result<(), RelayError> {
        let text = serde_json::to_string(frame).unwrap();
        self.sink
            .send(Message::Text(text.into()))
            .await
            .map_err(|error| RelayError::Unreachable(error.to_string()))
    }
}

#[async_trait::async_trait]
impl rein_transport::relay::RelayLink for RelRelayLink {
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
            let Some(msg) = self.stream.next().await else {
                return Ok(None);
            };
            let msg = msg.map_err(|error| RelayError::Unreachable(error.to_string()))?;
            let text = match msg {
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
async fn offline_computer_returns_daemon_offline_reason() {
    let db_url = std::env::var("REIN_TEST_DATABASE_URL").expect("REIN_TEST_DATABASE_URL");
    let relay = RelayServer::start_with_keys(
        "127.0.0.1:0".parse().unwrap(),
        &db_url,
        random_b64(32),
        random_b64(32),
    )
    .await;
    let daemon_dir = tempfile::tempdir().expect("daemon dir");
    let client_dir = tempfile::tempdir().expect("client dir");

    let daemon_id = load_or_create(&FileKeyStore::new(
        daemon_dir.path().join("transport-identity"),
    ))
    .expect("daemon id");
    let client_id = DeviceIdentity::generate().expect("client id");
    let subject = format!("rel-offline-{}", hex::encode(rand::random::<[u8; 8]>()));

    // Register daemon in Postgres, but deliberately do NOT start it.
    let (_d_client, _d_dev, machine_id) = mint_login(
        &relay,
        daemon_dir.path(),
        &daemon_id,
        ConnectDeviceKind::Daemon,
        Some("offline-box"),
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

    // Register daemon and link the account device, then take the daemon
    // offline so the machine is legitimately paired but disconnected.
    let daemon = RunningDaemon::start(daemon_dir.path(), "127.0.0.1:0".parse().unwrap(), &[]).await;
    let wait_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let machines = client_connect.machines().await.unwrap_or_default();
        if machines.iter().any(|m| m.id == machine_id && m.online) {
            break;
        }
        assert!(Instant::now() < wait_deadline, "daemon never registered");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }
    daemon.stop().await;
    let offline_deadline = Instant::now() + Duration::from_secs(5);
    loop {
        let machines = client_connect.machines().await.unwrap_or_default();
        if machines.iter().any(|m| m.id == machine_id && !m.online) {
            break;
        }
        assert!(
            Instant::now() < offline_deadline,
            "daemon never went offline"
        );
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let raw_url = client_connect
        .relay_websocket_url()
        .await
        .expect("mint relay url");
    let (mut socket, _) = tokio_tungstenite::connect_async_with_config(&raw_url, None, true)
        .await
        .expect("ws connect");
    let open = RelayOpen {
        machine_id,
        device_id: Some(client_dev_id),
        service: RelayService::Secure,
    };
    let frame = RelayFrame {
        conn_id: "offline-check".into(),
        kind: RelayFrameKind::Open,
        payload: serde_json::to_vec(&open).unwrap(),
    };
    socket
        .send(Message::Text(serde_json::to_string(&frame).unwrap().into()))
        .await
        .expect("send open");

    let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
    let err_code = loop {
        let msg = tokio::time::timeout_at(deadline, socket.next())
            .await
            .expect("relay did not answer for offline computer")
            .expect("stream ended")
            .expect("ws msg");
        if let Message::Text(text) = msg
            && let Ok(RelayServerEvent::Error { error, .. }) =
                serde_json::from_str::<RelayServerEvent>(&text)
        {
            break error.code;
        }
    };
    assert_eq!(err_code, "daemon_offline");

    let _ = socket.close(None).await;
    relay.stop().await;
}

#[tokio::test]
#[ignore]
async fn relay_restart_1012_recovers_cleanly() {
    let db_url = std::env::var("REIN_TEST_DATABASE_URL").expect("REIN_TEST_DATABASE_URL");
    let kek = random_b64(32);
    let signing_key = random_b64(32);
    let relay = RelayServer::start_with_keys(
        "127.0.0.1:0".parse().unwrap(),
        &db_url,
        kek.clone(),
        signing_key.clone(),
    )
    .await;
    let relay_addr = relay.addr;
    let daemon_dir = tempfile::tempdir().expect("daemon dir");
    let client_dir = tempfile::tempdir().expect("client dir");

    let daemon_id = load_or_create(&FileKeyStore::new(
        daemon_dir.path().join("transport-identity"),
    ))
    .expect("daemon id");
    let client_id = DeviceIdentity::generate().expect("client id");
    let subject = format!("rel-restart-{}", hex::encode(rand::random::<[u8; 8]>()));

    let (_d_client, _d_dev, machine_id) = mint_login(
        &relay,
        daemon_dir.path(),
        &daemon_id,
        ConnectDeviceKind::Daemon,
        Some("restart-box"),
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

    let daemon = RunningDaemon::start(daemon_dir.path(), "127.0.0.1:0".parse().unwrap(), &[]).await;
    let wait_deadline = Instant::now() + Duration::from_secs(10);
    loop {
        let machines = client_connect.machines().await.unwrap_or_default();
        if machines.iter().any(|m| m.id == machine_id && m.online) {
            break;
        }
        assert!(Instant::now() < wait_deadline, "daemon never registered");
        tokio::time::sleep(Duration::from_millis(25)).await;
    }

    let connector = Arc::new(DirectRelayConnector {
        client: Arc::clone(&client_connect),
        machine_id: machine_id.clone(),
        device_id: client_dev_id.clone(),
    });
    // Retry briefly if daemon's initial device allowlist sync is still in flight.
    let mut client = loop {
        let mut sid = [0u8; SESSION_ID_LEN];
        rand::fill(&mut sid);
        let cfg = EngineConfig::new(sid, client_id.clone(), daemon.daemon_pub);
        let path = ClientPath::relay(
            Arc::clone(&connector) as Arc<dyn RelayConnector>,
            "relay",
            None,
        );
        let mut c = Client::connect(ClientConfig::new(cfg, vec![path])).expect("connect");
        let mut ok = false;
        let step_deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while let Ok(Some(ev)) = tokio::time::timeout_at(step_deadline, c.recv()).await {
            match ev {
                ClientEvent::Established(_) => {
                    ok = true;
                    break;
                }
                ClientEvent::Closed { .. } => break,
                _ => {}
            }
        }
        if ok {
            break c;
        }
        c.close().await;
        tokio::time::sleep(Duration::from_millis(50)).await;
    };
    bootstrap_pipelined(&mut client, "relay-restart").await;

    // Graceful relay restart (1012).
    relay.graceful_stop().await;
    let relay2 = RelayServer::start_with_keys(relay_addr, &db_url, kek, signing_key).await;

    client
        .send(encode_frame(
            77,
            ClientRequest::ListThreads {
                filter: Default::default(),
            },
        ))
        .await
        .expect("send across relay restart");
    let body = recv_response(&mut client, 77, Duration::from_secs(10)).await;
    assert!(matches!(body, ResponseBody::Threads { .. }));

    client.close().await;
    daemon.stop().await;
    relay2.stop().await;
}
