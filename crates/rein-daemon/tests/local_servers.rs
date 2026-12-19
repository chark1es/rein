//! End-to-end tests for a thread's dev servers and the preview tunnel
//! (ADR-158).
//!
//! A real daemon runs a real HTTP server in a thread's terminal. The client
//! watches the thread, sees the server appear, tunnels to it and reads a
//! page through `tunnel_data` frames, exactly as the apps do.

#![cfg(unix)]

use std::collections::VecDeque;
use std::time::Duration;

use futures::{SinkExt, StreamExt};
use rein_daemon::auth::TokenStore;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_protocol::{
    BinaryFrame, BinaryKind, ClientFrame, ClientRequest, DeviceId, DeviceInfo, HostId,
    LocalServerDiscovery, LocalServerSource, LocalServersRequest, LocalServersView, ProtoErrorCode,
    ResponseBody, ServerFrame, ThreadId, TunnelAvailability, TunnelCloseReason,
};
use tokio::net::TcpStream;
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::{MaybeTlsStream, WebSocketStream, connect_async, tungstenite::Message};

struct TestDaemon {
    addr: std::net::SocketAddr,
    token: String,
    _dir: tempfile::TempDir,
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

async fn boot() -> TestDaemon {
    let dir = tempfile::tempdir().expect("tempdir");
    let config = Config {
        data_dir: dir.path().to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind"),
        extra_bind: None,
        log_level: "off".to_owned(),
        tailscale: rein_daemon::remote::TailscaleMode::Auto,
        network_access: None,
        network_port: 0,
    };
    let daemon = DaemonBuilder::new(config)
        .without_title_agents()
        .build()
        .await
        .expect("build");
    let token = TokenStore::new(dir.path())
        .load()
        .expect("read token")
        .expect("token exists");
    let bound = daemon.bind().await.expect("bind");
    let addr = bound.local_addr();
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
        _dir: dir,
        shutdown: Some(shutdown),
        task,
    }
}

struct Client {
    ws: WebSocketStream<MaybeTlsStream<TcpStream>>,
    next_id: u64,
    texts: VecDeque<ServerFrame>,
    binaries: VecDeque<BinaryFrame>,
}

impl Client {
    async fn connect(daemon: &TestDaemon) -> Self {
        let url = format!("ws://{}/ws?token={}", daemon.addr, daemon.token);
        let (ws, _) = connect_async(url).await.expect("connect");
        let mut client = Self {
            ws,
            next_id: 1,
            texts: VecDeque::new(),
            binaries: VecDeque::new(),
        };
        let hello = client
            .request(ClientRequest::Hello {
                protocol_version: rein_protocol::PROTOCOL_VERSION,
                device: DeviceInfo {
                    device_id: DeviceId::new("dev_test"),
                    name: "local servers test".into(),
                    platform: "linux".into(),
                    app_version: "0.1.0".into(),
                },
            })
            .await
            .expect("hello");
        match hello {
            ResponseBody::Hello { local_servers, .. } => assert!(local_servers),
            other => panic!("unexpected hello: {other:?}"),
        }
        client
    }

    async fn pump(&mut self) {
        let message = tokio::time::timeout(Duration::from_secs(20), self.ws.next())
            .await
            .expect("timed out waiting for a frame")
            .expect("socket closed")
            .expect("websocket error");
        match message {
            Message::Text(text) => self
                .texts
                .push_back(serde_json::from_str(&text).expect("parse ServerFrame")),
            Message::Binary(bytes) => self
                .binaries
                .push_back(BinaryFrame::decode(&bytes).expect("decode binary")),
            _ => {}
        }
    }

    async fn send(&mut self, body: ClientRequest) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let frame = ClientFrame { id, body };
        self.ws
            .send(Message::Text(serde_json::to_string(&frame).unwrap().into()))
            .await
            .expect("send");
        id
    }

    async fn send_binary(&mut self, frame: BinaryFrame) {
        self.ws
            .send(Message::Binary(frame.encode().into()))
            .await
            .expect("send binary");
    }

    async fn request(
        &mut self,
        body: ClientRequest,
    ) -> Result<ResponseBody, rein_protocol::ProtoError> {
        let id = self.send(body).await;
        loop {
            if let Some(index) = self.texts.iter().position(
                |frame| matches!(frame, ServerFrame::Response { id: rid, .. } if *rid == id),
            ) {
                let Some(ServerFrame::Response { result, .. }) = self.texts.remove(index) else {
                    unreachable!()
                };
                return result;
            }
            self.pump().await;
        }
    }

    /// The next `local_servers_changed` frame.
    async fn next_change(&mut self) -> LocalServersView {
        loop {
            if let Some(index) = self
                .texts
                .iter()
                .position(|frame| matches!(frame, ServerFrame::LocalServersChanged { .. }))
            {
                let Some(ServerFrame::LocalServersChanged { view }) = self.texts.remove(index)
                else {
                    unreachable!()
                };
                return view;
            }
            self.pump().await;
        }
    }

    async fn next_close(&mut self) -> (u32, TunnelCloseReason) {
        loop {
            if let Some(index) = self
                .texts
                .iter()
                .position(|frame| matches!(frame, ServerFrame::TunnelClosed { .. }))
            {
                let Some(ServerFrame::TunnelClosed { stream_id, reason }) =
                    self.texts.remove(index)
                else {
                    unreachable!()
                };
                return (stream_id, reason);
            }
            self.pump().await;
        }
    }

    async fn next_binary(&mut self) -> BinaryFrame {
        loop {
            if let Some(frame) = self.binaries.pop_front() {
                return frame;
            }
            self.pump().await;
        }
    }
}

fn local(request: LocalServersRequest) -> ClientRequest {
    ClientRequest::LocalServers { request }
}

fn python() -> Option<String> {
    ["python3", "python"].into_iter().find_map(|name| {
        std::process::Command::new(name)
            .arg("--version")
            .output()
            .ok()
            .filter(|output| output.status.success())
            .map(|_| name.to_owned())
    })
}

/// A page server that answers every request with a fixed body.
const SERVER: &str = r#"
import http.server
class Page(http.server.BaseHTTPRequestHandler):
    def do_GET(self):
        body = b"hello from the dev server"
        self.send_response(200)
        self.send_header("Content-Length", str(len(body)))
        self.end_headers()
        self.wfile.write(body)
    def log_message(self, *args):
        pass
http.server.HTTPServer(("127.0.0.1", 0), Page).serve_forever()
"#;

#[tokio::test]
async fn a_terminal_s_server_is_listed_and_reachable_through_the_tunnel() {
    let Some(python) = python() else {
        eprintln!("skipped: no python on this machine");
        return;
    };
    let daemon = boot().await;
    let mut client = Client::connect(&daemon).await;
    let host = match client.request(ClientRequest::ListHosts).await.unwrap() {
        ResponseBody::Hosts { hosts } => hosts[0].host_id.clone(),
        other => panic!("unexpected hosts: {other:?}"),
    };
    let thread_id = ThreadId::new("t_dev_server");

    // The thread has started nothing yet.
    let view = match client
        .request(local(LocalServersRequest::Watch {
            thread_id: Some(thread_id.clone()),
            background: false,
        }))
        .await
        .unwrap()
    {
        ResponseBody::LocalServers { view } => view,
        other => panic!("unexpected watch answer: {other:?}"),
    };
    assert_eq!(view.discovery, LocalServerDiscovery::On);
    assert_eq!(view.tunnel, TunnelAvailability::Available);
    assert!(view.servers.is_empty());

    let cwd = tempfile::tempdir().unwrap();
    let terminal = match client
        .request(ClientRequest::TerminalOpen {
            thread_id: Some(thread_id.clone()),
            host: HostId::new(host.as_ref()),
            cwd: cwd.path().to_string_lossy().into_owned(),
            shell: Some(python),
            args: vec!["-c".into(), SERVER.into()],
            cols: 80,
            rows: 24,
        })
        .await
        .expect("open terminal")
    {
        ResponseBody::TerminalOpened { terminal } => terminal,
        other => panic!("unexpected open: {other:?}"),
    };

    // The server appears without the client asking again.
    let view = loop {
        let view = client.next_change().await;
        if !view.servers.is_empty() {
            break view;
        }
    };
    assert_eq!(view.thread_id, thread_id);
    let server = &view.servers[0];
    assert_eq!(
        server.source,
        LocalServerSource::Terminal {
            terminal_id: terminal.terminal_id.clone()
        }
    );
    let port = server.port;

    // Another thread cannot reach it.
    let refused = client
        .request(local(LocalServersRequest::OpenTunnel {
            thread_id: ThreadId::new("t_other"),
            port,
        }))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ProtoErrorCode::Forbidden);

    let stream_id = match client
        .request(local(LocalServersRequest::OpenTunnel {
            thread_id: thread_id.clone(),
            port,
        }))
        .await
        .expect("open tunnel")
    {
        ResponseBody::TunnelOpened { stream_id } => stream_id,
        other => panic!("unexpected tunnel answer: {other:?}"),
    };
    // The first ack lets the server's bytes flow.
    client
        .send_binary(BinaryFrame::new(BinaryKind::TunnelAck, stream_id, 0))
        .await;
    let request = b"GET / HTTP/1.0\r\nHost: localhost\r\n\r\n".to_vec();
    let request_len = request.len() as u64;
    let mut data = BinaryFrame::new(BinaryKind::TunnelData, stream_id, 0);
    data.payload = request;
    client.send_binary(data).await;

    let mut response = Vec::new();
    let mut acked_request = false;
    loop {
        let frame = client.next_binary().await;
        assert_eq!(frame.stream_id, stream_id);
        match frame.kind {
            BinaryKind::TunnelAck => {
                assert_eq!(frame.seq, request_len);
                acked_request = true;
            }
            BinaryKind::TunnelData if frame.payload.is_empty() => break,
            BinaryKind::TunnelData => {
                response.extend_from_slice(&frame.payload);
                client
                    .send_binary(BinaryFrame::new(
                        BinaryKind::TunnelAck,
                        stream_id,
                        response.len() as u64,
                    ))
                    .await;
            }
            other => panic!("unexpected binary frame {other:?}"),
        }
    }
    assert!(acked_request);
    let response = String::from_utf8_lossy(&response);
    assert!(response.starts_with("HTTP/1.0 200"), "{response}");
    assert!(
        response.ends_with("hello from the dev server"),
        "{response}"
    );

    // HTTP/1.0: the server closed, so the client closes its half too.
    client
        .send_binary(BinaryFrame::new(BinaryKind::TunnelData, stream_id, 0))
        .await;
    let (closed, reason) = client.next_close().await;
    assert_eq!(closed, stream_id);
    assert_eq!(reason, TunnelCloseReason::Closed);

    // Turning the setting off is heard by the watcher and refuses tunnels.
    match client
        .request(local(LocalServersRequest::SetTunnelEnabled {
            enabled: false,
        }))
        .await
        .unwrap()
    {
        ResponseBody::PreviewTunnelSettings { settings, .. } => assert!(!settings.enabled),
        other => panic!("unexpected settings answer: {other:?}"),
    }
    let view = client.next_change().await;
    assert_eq!(view.tunnel, TunnelAvailability::TurnedOff);
    let refused = client
        .request(local(LocalServersRequest::OpenTunnel {
            thread_id: thread_id.clone(),
            port,
        }))
        .await
        .unwrap_err();
    assert_eq!(refused.code, ProtoErrorCode::Forbidden);

    // Closing the terminal removes the server from the list.
    client
        .request(ClientRequest::TerminalClose {
            terminal_id: terminal.terminal_id,
        })
        .await
        .expect("close terminal");
    loop {
        let view = client.next_change().await;
        if view.servers.is_empty() {
            break;
        }
    }
    daemon.stop().await;
}
