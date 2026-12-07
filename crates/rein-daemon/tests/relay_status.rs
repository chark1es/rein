//! The relay link status a real daemon reports over `/ws` (ADR-090).
//!
//! A daemon started signed out says so on the first request: the status is
//! set before the connector task runs. A signed-in daemon dials a relay
//! endpoint this test owns, which refuses the upgrade, and the link settles in
//! `connecting` with a reason code instead of text. The sign-in-later and
//! timing paths run on a paused clock in `remote::relay`'s unit tests.

use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::remote::{Credentials, TailscaleMode};
use rein_harness::FakeHarness;
use rein_protocol::{
    ClientFrame, ClientRequest, DeviceId, DeviceInfo, RelayLinkError, RelayLinkState,
    RelayLinkStatus, ResponseBody, ServerFrame,
};
use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn request(ws: &mut Socket, id: u64, body: ClientRequest) -> ResponseBody {
    let text = serde_json::to_string(&ClientFrame { id, body }).expect("serialise");
    ws.send(text.into()).await.expect("send frame");
    loop {
        let message = tokio::time::timeout(Duration::from_secs(10), ws.next())
            .await
            .expect("a reply in time")
            .expect("socket open")
            .expect("socket ok");
        let tokio_tungstenite::tungstenite::Message::Text(text) = message else {
            continue;
        };
        let frame: ServerFrame = serde_json::from_str(&text).expect("parse frame");
        if let ServerFrame::Response {
            id: response_id,
            result,
        } = frame
            && response_id == id
        {
            return result.expect("request succeeds");
        }
    }
}

async fn relay_status(ws: &mut Socket, id: u64) -> RelayLinkStatus {
    match request(ws, id, ClientRequest::GetRelayStatus).await {
        ResponseBody::RelayStatus { status } => status,
        other => panic!("unexpected response {other:?}"),
    }
}

/// A relay endpoint the test owns for the whole run: it answers every
/// upgrade with `502 Bad Gateway` and reports each one it refused.
async fn refusing_relay() -> (u16, tokio::sync::mpsc::UnboundedReceiver<()>) {
    use tokio::io::{AsyncReadExt, AsyncWriteExt};
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the refusing relay");
    let port = listener.local_addr().expect("addr").port();
    let (refused, rx) = tokio::sync::mpsc::unbounded_channel();
    tokio::spawn(async move {
        while let Ok((mut socket, _)) = listener.accept().await {
            let refused = refused.clone();
            tokio::spawn(async move {
                let mut request = [0u8; 4096];
                let _ = socket.read(&mut request).await;
                let _ = socket
                    .write_all(b"HTTP/1.1 502 Bad Gateway\r\ncontent-length: 0\r\nconnection: close\r\n\r\n")
                    .await;
                let _ = socket.shutdown().await;
                let _ = refused.send(());
            });
        }
    });
    (port, rx)
}

struct Running {
    ws: Socket,
    shutdown: tokio::sync::oneshot::Sender<()>,
    task: tokio::task::JoinHandle<anyhow::Result<()>>,
    _dir: tempfile::TempDir,
}

/// Boots a daemon on `dir` and opens its `/ws`.
async fn boot(dir: tempfile::TempDir) -> Running {
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: TailscaleMode::Off,
        network_access: Some(false),
        network_port: 0,
    };
    let daemon = DaemonBuilder::new(config)
        .without_title_agents()
        .with_harness(Arc::new(FakeHarness::new()))
        .build()
        .await
        .expect("build daemon");
    let token = TokenStore::new(dir.path())
        .load()
        .expect("read token")
        .expect("token exists");
    let bound = daemon.bind().await.expect("bind daemon");
    let addr = bound.local_addr();
    let (shutdown, stopped) = tokio::sync::oneshot::channel::<()>();
    let task = tokio::spawn(async move {
        bound
            .serve(async move {
                let _ = stopped.await;
            })
            .await
    });
    let (mut ws, _) = connect_async(format!("ws://{addr}/ws?token={token}"))
        .await
        .expect("connect /ws");
    let hello = ClientRequest::Hello {
        protocol_version: rein_protocol::PROTOCOL_VERSION,
        device: DeviceInfo {
            device_id: DeviceId::new("dev_local"),
            name: "relay status test".into(),
            platform: "linux".into(),
            app_version: "0.1.0".into(),
        },
    };
    request(&mut ws, 1, hello).await;
    Running {
        ws,
        shutdown,
        task,
        _dir: dir,
    }
}

impl Running {
    async fn stop(self) {
        let _ = self.shutdown.send(());
        let _ = self.task.await;
    }
}

#[tokio::test]
async fn a_daemon_started_signed_out_says_so_on_the_first_request() {
    let mut daemon = boot(tempfile::tempdir().expect("tempdir")).await;
    // The status is set before the connector task runs, so the very first
    // answer is already the truth: no polling, no waiting.
    let status = relay_status(&mut daemon.ws, 2).await;
    assert_eq!(status.state, RelayLinkState::NotSignedIn);
    daemon.stop().await;
}

#[tokio::test]
async fn a_refused_upgrade_is_reported_with_its_reason_and_status() {
    let (port, mut refused) = refusing_relay().await;
    let dir = tempfile::tempdir().expect("tempdir");
    // What `reind login` leaves behind, built at runtime.
    let secret = |kind: &str| format!("{kind}-{}", uuid::Uuid::now_v7());
    Credentials {
        connect_url: format!("http://127.0.0.1:{port}"),
        user_id: "user-1".to_owned(),
        device_id: "device-1".to_owned(),
        machine_id: "machine-1".to_owned(),
        access_token: secret("access"),
        refresh_token: secret("refresh"),
        expires_at: chrono::Utc::now().timestamp() + 3600,
        token_type: "Bearer".to_owned(),
    }
    .save(dir.path())
    .expect("save session");
    let mut daemon = boot(dir).await;

    // The connector dials at start; wait for the endpoint to refuse it.
    tokio::time::timeout(Duration::from_secs(10), refused.recv())
        .await
        .expect("the connector dialled the relay")
        .expect("endpoint running");
    // The daemon records the refusal right after reading the answer; each
    // request is one round trip, so this settles within a few.
    let mut id = 2;
    let status = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            id += 1;
            let status = relay_status(&mut daemon.ws, id).await;
            if status.last_error.is_some() {
                return status;
            }
        }
    })
    .await
    .expect("the refusal is reported");
    assert_eq!(status.state, RelayLinkState::Connecting, "{status:?}");
    assert_eq!(status.last_error, Some(RelayLinkError::Refused));
    assert_eq!(status.http_status, Some(502));
    assert!(status.next_retry_at.is_some());
    assert_eq!(
        status.connect_url.as_deref(),
        Some(format!("http://127.0.0.1:{port}").as_str())
    );
    daemon.stop().await;
}
