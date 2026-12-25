//! The relay link status a real daemon reports over `/ws` (ADR-090).
//!
//! A daemon started signed out says so on the first request: the status is
//! set before the connector task runs. A signed-in daemon dials a relay
//! endpoint this test owns, which refuses the upgrade, and the link settles in
//! `connecting` with a reason code instead of text. The sign-in-later and
//! timing paths run on a paused clock in `remote::relay`'s unit tests. The
//! desktop's sign-in of a signed-out computer (ADR-096) runs end to end
//! against a rein-connect stand-in that accepts the relay socket, until the
//! link is `connected`.

use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::remote::{Credentials, TailscaleMode};
use rein_harness::FakeHarness;
use rein_protocol::{
    ClientFrame, ClientRequest, ConnectSignInOutcome, DeviceId, DeviceInfo, RelayLinkError,
    RelayLinkState, RelayLinkStatus, RelaySignInState, ResponseBody, ServerFrame,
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
        sign_in_id: "sign-in-1".into(),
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

/// A rein-connect stand-in that starts a device grant, approves it on the
/// first poll, and accepts the relay WebSocket the new session then dials.
/// Each accepted upgrade is reported on the channel, and the socket is held
/// open until the daemon closes it.
async fn approving_connect() -> (String, tokio::sync::mpsc::UnboundedReceiver<()>) {
    use axum::extract::ws::WebSocketUpgrade;
    use axum::routing::{get, post};
    let secret = |kind: &str| format!("{kind}-{}", uuid::Uuid::now_v7());
    let start = serde_json::json!({
        "grant_id": uuid::Uuid::now_v7().to_string(),
        "user_code": "WXYZ-2345",
        "verification_uri": "https://idp.test/device",
        "verification_uri_complete": null,
        "expires_in": 600,
        "interval": 5,
    });
    let approved = serde_json::json!({
        "status": "approved",
        "tokens": {
            "access_token": secret("access"),
            "refresh_token": secret("refresh"),
            "expires_in": 3600,
            "token_type": "Bearer",
        },
        "user": {"id": "user-1", "email": null, "display_name": null, "avatar_url": null},
        "device": {
            "id": "device-1",
            "kind": "daemon",
            "name": "desk",
            "machine_id": "machine-1",
            "proof_public_key": "",
            "noise_static_public_key": null,
            "platform": "linux",
            "last_seen": null,
            "created_at": chrono::Utc::now(),
            "revoked_at": null,
        },
        "retry_after": null,
    });
    let (upgraded, rx) = tokio::sync::mpsc::unbounded_channel::<()>();
    let app = axum::Router::new()
        .route(
            "/v1/auth/device/start",
            post(move || async move { axum::Json(start) }),
        )
        .route(
            "/v1/auth/device/poll",
            post(move || async move { axum::Json(approved) }),
        )
        .route(
            "/relay",
            get(move |upgrade: WebSocketUpgrade| async move {
                upgrade.on_upgrade(move |mut socket| async move {
                    let _ = upgraded.send(());
                    while let Some(Ok(_)) = socket.recv().await {}
                })
            }),
        );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the rein-connect stand-in");
    let url = format!("http://{}", listener.local_addr().expect("addr"));
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    (url, rx)
}

#[tokio::test]
async fn the_desktop_signs_a_signed_out_computer_in_and_the_link_follows() {
    let (connect, mut upgraded) = approving_connect().await;
    let dir = tempfile::tempdir().expect("tempdir");
    let data = dir.path().to_path_buf();
    let mut daemon = boot(dir).await;
    assert_eq!(
        relay_status(&mut daemon.ws, 2).await.state,
        RelayLinkState::NotSignedIn
    );

    let started = request(
        &mut daemon.ws,
        3,
        ClientRequest::StartConnectSignIn {
            connect_url: connect.clone(),
            provider: "orbit".into(),
            machine_name: Some("desk".into()),
            expected_user_id: Some("user-1".into()),
            replace: false,
        },
    )
    .await;
    let ResponseBody::ConnectSignIn {
        sign_in: ConnectSignInOutcome::Started { user_code, .. },
    } = started
    else {
        panic!("expected a started sign-in, got {started:?}");
    };
    assert_eq!(user_code, "WXYZ-2345");

    // The background poll saves the session and the connector dials with
    // it; the relay stand-in says when it accepted the socket.
    tokio::time::timeout(Duration::from_secs(20), upgraded.recv())
        .await
        .expect("the connector dialled the relay")
        .expect("the stand-in is running");
    // The daemon marks the link connected right after the upgrade, and the
    // sign-in reported `signed_in` before it woke the connector, so both hold
    // within a few round trips.
    let mut id = 3;
    let status = tokio::time::timeout(Duration::from_secs(10), async {
        loop {
            id += 1;
            let status = relay_status(&mut daemon.ws, id).await;
            if status.state == RelayLinkState::Connected {
                return status;
            }
            tokio::task::yield_now().await;
        }
    })
    .await
    .expect("the link reaches connected");
    assert_eq!(status.connect_url.as_deref(), Some(connect.as_str()));
    let sign_in = status.sign_in.expect("the sign-in is reported");
    assert_eq!(sign_in.state, RelaySignInState::SignedIn);
    let saved = Credentials::load(&data)
        .expect("read session")
        .expect("session saved");
    assert_eq!(saved.machine_id, "machine-1");

    // Signed in now: a second start changes nothing.
    id += 1;
    let again = request(
        &mut daemon.ws,
        id,
        ClientRequest::StartConnectSignIn {
            connect_url: connect.clone(),
            provider: "orbit".into(),
            machine_name: None,
            expected_user_id: Some("user-1".into()),
            replace: false,
        },
    )
    .await;
    assert!(matches!(
        again,
        ResponseBody::ConnectSignIn {
            sign_in: ConnectSignInOutcome::AlreadySignedIn
        }
    ));
    daemon.stop().await;
}
