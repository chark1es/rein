//! The relay link status a real daemon reports over `/ws` (ADR-090).
//!
//! The connector follows the stored rein-connect session, so a daemon started
//! signed out reports `not_signed_in`, and a session written afterwards (what
//! `reind login` does from another process) starts the connector without a
//! restart. The relay here is a closed local port, so the link settles in
//! `connecting` with a reason code instead of text.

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

/// Asks until `done` holds, for at most `within`.
async fn wait_for(
    ws: &mut Socket,
    next_id: &mut u64,
    within: Duration,
    done: impl Fn(&RelayLinkStatus) -> bool,
) -> RelayLinkStatus {
    let deadline = tokio::time::Instant::now() + within;
    loop {
        *next_id += 1;
        let status = relay_status(ws, *next_id).await;
        if done(&status) || tokio::time::Instant::now() >= deadline {
            return status;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
}

/// A local port with nothing listening.
fn closed_port() -> u16 {
    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind");
    listener.local_addr().expect("addr").port()
}

#[tokio::test]
async fn a_daemon_reports_its_relay_link_and_follows_a_later_sign_in() {
    let dir = tempfile::tempdir().expect("tempdir");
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
    let mut next_id = 1;

    let status = wait_for(&mut ws, &mut next_id, Duration::from_secs(5), |status| {
        status.state == RelayLinkState::NotSignedIn
    })
    .await;
    assert_eq!(status.state, RelayLinkState::NotSignedIn);

    // What `reind login` leaves behind, built at runtime.
    let secret = |kind: &str| format!("{kind}-{}", uuid::Uuid::now_v7());
    Credentials {
        connect_url: format!("http://127.0.0.1:{}", closed_port()),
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

    // The connector notices within its poll interval and dials; nothing is
    // listening, so it backs off with a reason code and a retry time.
    let status = wait_for(&mut ws, &mut next_id, Duration::from_secs(10), |status| {
        status.state == RelayLinkState::Connecting && status.next_retry_at.is_some()
    })
    .await;
    assert_eq!(status.state, RelayLinkState::Connecting, "{status:?}");
    assert_eq!(status.last_error, Some(RelayLinkError::Unreachable));
    assert!(status.next_retry_at.is_some());

    let _ = shutdown.send(());
    let _ = task.await;
}
