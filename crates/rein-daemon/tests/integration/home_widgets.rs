//! The phone's widget list over a real socket (ADR-276): read, pushed when an
//! agent changes it, and removed by the person.

use std::sync::Arc;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::home_widgets::HomeWidgetContent;
use rein_protocol::{
    ClientFrame, ClientRequest, DeviceId, DeviceInfo, HomeWidgetsRequest, HomeWidgetsView,
    ResponseBody, ServerFrame, ThreadId,
};
use tokio::net::TcpStream;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

type Socket = WebSocketStream<MaybeTlsStream<TcpStream>>;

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

async fn request(ws: &mut Socket, id: u64, body: ClientRequest) -> ResponseBody {
    let text = serde_json::to_string(&ClientFrame { id, body }).expect("encode");
    ws.send(Message::Text(text.into())).await.expect("send");
    next(ws, |frame| match frame {
        ServerFrame::Response { id: got, result } if got == id => Some(result.expect("answered")),
        _ => None,
    })
    .await
}

async fn widgets(ws: &mut Socket, id: u64, operation: HomeWidgetsRequest) -> HomeWidgetsView {
    match request(ws, id, ClientRequest::HomeWidgets { request: operation }).await {
        ResponseBody::HomeWidgets { view } => view,
        other => panic!("unexpected answer: {other:?}"),
    }
}

#[tokio::test]
async fn a_phone_reads_follows_and_removes_what_an_agent_keeps() {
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
    let store = Arc::clone(&bound.app_state().home_widgets);
    let url = format!("ws://{}/ws?token={token}", bound.local_addr());
    let (stop, stopped) = tokio::sync::oneshot::channel::<()>();
    let serving = tokio::spawn(bound.serve(async move {
        let _ = stopped.await;
    }));

    let (mut phone, _) = connect_async(url).await.expect("connect");
    let hello = ClientRequest::Hello {
        protocol_version: rein_protocol::PROTOCOL_VERSION,
        device: DeviceInfo {
            device_id: DeviceId::new("dev_test"),
            name: "Phone".into(),
            platform: "android".into(),
            app_version: "0.1.0".into(),
        },
    };
    match request(&mut phone, 1, hello).await {
        ResponseBody::Hello { home_widgets, .. } => assert!(home_widgets),
        other => panic!("unexpected hello: {other:?}"),
    }
    let before = widgets(&mut phone, 2, HomeWidgetsRequest::List).await;
    assert!(before.widgets.is_empty());

    let made = store
        .create(
            ThreadId::new("th_1"),
            HomeWidgetContent {
                title: "Release".into(),
                value: Some("7 of 9".into()),
                ..HomeWidgetContent::default()
            },
        )
        .expect("create");
    let pushed = next(&mut phone, |frame| match frame {
        ServerFrame::HomeWidgetsChanged { view } => Some(view),
        _ => None,
    })
    .await;
    assert!(pushed.revision > before.revision);
    assert_eq!(pushed.widgets, std::slice::from_ref(&made));

    let remove = HomeWidgetsRequest::Remove { id: made.id };
    let after = widgets(&mut phone, 3, remove.clone()).await;
    assert!(after.widgets.is_empty());
    // Removing it again is no error.
    assert_eq!(widgets(&mut phone, 4, remove).await, after);

    let _ = stop.send(());
    let _ = serving.await;
}
