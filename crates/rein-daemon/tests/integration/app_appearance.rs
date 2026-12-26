//! An agent's appearance call, from the daemon to a connected app and back,
//! over a real socket.

use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rein_daemon::app_appearance::CallError;
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_protocol::{
    APP_APPEARANCE_VERSION, AppAppearanceOp, AppAppearanceRequest, AppAppearanceResult,
    ClientFrame, ClientRequest, DeviceId, DeviceInfo, ProtoErrorCode, ResponseBody, ServerFrame,
};
use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

async fn send(ws: &mut Socket, id: u64, body: ClientRequest) {
    let text = serde_json::to_string(&ClientFrame { id, body }).expect("encode");
    ws.send(Message::Text(text.into())).await.expect("send");
}

/// The next frame `wanted` takes; everything else is skipped.
async fn next<T>(ws: &mut Socket, wanted: impl Fn(ServerFrame) -> Option<T>) -> T {
    tokio::time::timeout(Duration::from_secs(20), async {
        loop {
            let message = ws.next().await.expect("socket closed").expect("websocket");
            if let Message::Text(text) = message
                && let Some(found) = wanted(serde_json::from_str(&text).expect("a frame"))
            {
                return found;
            }
        }
    })
    .await
    .expect("timed out waiting for a frame")
}

async fn request(
    ws: &mut Socket,
    id: u64,
    body: ClientRequest,
) -> Result<ResponseBody, ProtoErrorCode> {
    send(ws, id, body).await;
    next(ws, |frame| match frame {
        ServerFrame::Response { id: got, result } if got == id => {
            Some(result.map_err(|error| error.code))
        }
        _ => None,
    })
    .await
}

#[tokio::test]
async fn a_call_reaches_the_app_that_offered_itself_and_ends_with_its_socket() {
    let dir = tempfile::tempdir().expect("tempdir");
    let daemon = DaemonBuilder::new(Config {
        data_dir: dir.path().to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    })
    .without_title_agents()
    .build()
    .await
    .expect("build");
    let token = TokenStore::new(dir.path())
        .load()
        .expect("read token")
        .expect("token exists");
    let bound = daemon.bind().await.expect("bind");
    let apps = Arc::clone(&bound.app_state().app_appearance);
    let url = format!("ws://{}/ws?token={token}", bound.local_addr());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(bound.serve(async move {
        let _ = stopped.await;
    }));

    let (mut ws, _) = connect_async(url).await.expect("connect");
    let hello = ClientRequest::Hello {
        protocol_version: rein_protocol::PROTOCOL_VERSION,
        device: DeviceInfo {
            device_id: DeviceId::new("dev_test"),
            name: "Desk".into(),
            platform: "linux".into(),
            app_version: "0.1.0".into(),
        },
    };
    match request(&mut ws, 1, hello).await.expect("hello") {
        ResponseBody::Hello { app_appearance, .. } => assert!(app_appearance),
        other => panic!("unexpected hello: {other:?}"),
    }
    assert_eq!(
        apps.call(None, AppAppearanceOp::Read).await,
        Err(CallError::NoApp),
        "connecting alone offers nothing"
    );

    let host = AppAppearanceRequest::Host {
        active: true,
        version: APP_APPEARANCE_VERSION,
    };
    let offered = request(&mut ws, 2, ClientRequest::AppAppearance { request: host }).await;
    assert_eq!(offered, Ok(ResponseBody::Ack));
    assert_eq!(apps.apps()[0].name, "Desk");

    let ask = || {
        let apps = Arc::clone(&apps);
        tokio::spawn(async move { apps.call(None, AppAppearanceOp::Read).await })
    };
    let called = |frame| match frame {
        ServerFrame::AppAppearanceCall { call_id, op } => Some((call_id, op)),
        _ => None,
    };
    let answer = AppAppearanceResult::Err {
        message: "not now".into(),
    };
    let reply = |call_id| ClientRequest::AppAppearance {
        request: AppAppearanceRequest::Reply {
            call_id,
            result: answer.clone(),
        },
    };

    let call = ask();
    let (call_id, op) = next(&mut ws, called).await;
    assert_eq!(op, AppAppearanceOp::Read);
    assert_eq!(
        request(&mut ws, 3, reply(call_id)).await,
        Ok(ResponseBody::Ack)
    );
    assert_eq!(call.await.expect("call").expect("answered").1, answer);
    assert_eq!(
        request(&mut ws, 4, reply(call_id)).await,
        Err(ProtoErrorCode::NotFound),
        "nobody waits for a second reply"
    );

    let call = ask();
    next(&mut ws, called).await;
    drop(ws);
    assert_eq!(call.await.expect("call"), Err(CallError::AppGone));
    assert!(apps.apps().is_empty());

    let _ = stop.send(());
    let _ = serving.await;
}
