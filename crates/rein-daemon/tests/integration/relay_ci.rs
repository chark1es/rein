//! Postgres-backed relay coverage that runs without OrbitID.
//!
//! The full remote e2e in `remote.rs` signs devices in through a real OIDC
//! provider. These tests replace only that step: they mint a real user, device
//! and session through rein-connect's own store (the same rows a device-grant
//! approval produces) and persist the resulting [`Credentials`] for the daemon.
//! Everything after login is the shipping path: the real axum router, the real
//! Postgres schema, the daemon's own relay connector and registry, the real
//! Noise transport and the shipping multipath client.
//!
//! Ignored by default because they need Postgres. The `rust-test-integration` CI job
//! sets `REIN_TEST_DATABASE_URL` and runs them through
//! `scripts/ci-postgres-tests.sh`. By hand, keep the `relay_ci::` filter: other
//! ignored tests in this program spend tokens. The OrbitID suite stays the full
//! end-to-end run (`scripts/test-remote.sh`).

use std::collections::VecDeque;
use std::net::SocketAddr;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use axum::Router;
use axum::http::{StatusCode, header};
use axum::response::{IntoResponse, Response};
use axum::routing::post;
use base64::Engine as _;
use base64::engine::general_purpose::URL_SAFE_NO_PAD;
use chrono::Utc;
use futures::{SinkExt as _, StreamExt as _};
use rein_connect::api::{AppState, build_state, router as connect_router};
use rein_connect::config::Config as ConnectConfig;
use rein_connect::crypto::random_b64;
use rein_connect::store::NewDevice;
use rein_core::LifecycleSettings;
use rein_daemon::config::Config;
use rein_daemon::daemon::DaemonBuilder;
use rein_daemon::mcp::McpService;
use rein_daemon::remote::{ConnectClient, Credentials, ProofKey, TailscaleMode};
use rein_daemon::threads::ThreadManagerOptions;
use rein_harness::FakeHarness;
use rein_mcp::session::McpScope;
use rein_protocol::{
    ClientFrame, ClientRequest, ConnectDeviceKind, DeviceId, DeviceInfo, HarnessKind, HostId,
    McpEnabledMatrix, McpRequest, McpServerInput, McpSharePolicy, McpTransportInput,
    PROTOCOL_VERSION, PairScope, PairingClaimRequest, ProtoError, RelayOpen, RelayService,
    ResponseBody, RuntimeMode, ServerFrame,
};
use rein_transport::client::{Client, ClientConfig, ClientEvent, ClientPath};
use rein_transport::engine::EngineConfig;
use rein_transport::keys::{DeviceIdentity, FileKeyStore, load_or_create};
use rein_transport::relay::{
    RelayConnector, RelayError, RelayFrame as WireRelayFrame, RelayRequest, RelayRole,
};
use rein_transport::server::{SecureOptions, SecureService};
use rein_transport::wire::SESSION_ID_LEN;
use serde_json::{Value, json};
use tokio::sync::oneshot;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;

fn database_url() -> String {
    rein_protocol::legacy::env_var("REIN_TEST_DATABASE_URL").expect(
        "REIN_TEST_DATABASE_URL must be set; run this in the rust-test-integration CI job or \
         ./scripts/test-connect.sh",
    )
}

/// An in-process rein-connect on a real TCP port and the CI Postgres schema.
///
/// No OIDC provider is configured: the tests never call the device grant, they
/// mint the session row it would have produced.
struct RelayServer {
    base_url: String,
    state: AppState,
    task: JoinHandle<()>,
}

impl RelayServer {
    async fn start() -> Self {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
            .await
            .expect("bind the in-process relay");
        let addr = listener.local_addr().expect("relay address");
        let base_url = format!("http://{addr}");
        let mut config = ConnectConfig {
            public_base_url: base_url.clone(),
            database_url: database_url(),
            kek: random_b64(32),
            signing_key: Some(random_b64(32)),
            allow_insecure: true,
            ..ConnectConfig::default()
        };
        // The daemons reconnect eagerly while the test converges.
        config.rate_limits.per_ip_per_minute = 10_000;
        config.rate_limits.auth_per_minute = 10_000;
        config.rate_limits.pairing_per_hour = 10_000;
        config.rate_limits.relay_connects_per_minute = 10_000;
        config.normalise().expect("normalise relay configuration");
        let state = build_state(config).await.expect("build relay state");
        let app = connect_router(state.clone());
        let task = tokio::spawn(async move {
            axum::serve(listener, app).await.expect("serve relay");
        });
        Self {
            base_url,
            state,
            task,
        }
    }

    async fn stop(self) {
        self.task.abort();
        let _ = self.task.await;
    }
}

/// Mints the store rows a successful device-grant approval would create and
/// persists the daemon-side session file.
///
/// `complete_login` + `issue_session` are the production store calls the relay
/// makes when it approves a grant; writing [`Credentials`] is what
/// `reind login` writes. No test-only endpoint or auth bypass is involved.
async fn mint_login(
    relay: &RelayServer,
    data_dir: &Path,
    identity: &DeviceIdentity,
    kind: ConnectDeviceKind,
    machine_name: Option<&str>,
    subject: &str,
) -> ConnectClient {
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
            Some("Relay CI"),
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
    let credentials = Credentials {
        sign_in_id: "sign-in-1".into(),
        connect_url: relay.base_url.clone(),
        user_id: user.id.to_string(),
        device_id: device.id.to_string(),
        machine_id: device
            .machine_id
            .map(|id| id.to_string())
            .unwrap_or_default(),
        access_token: issued.tokens.access_token,
        refresh_token: issued.tokens.refresh_token,
        expires_at: Utc::now().timestamp() + issued.tokens.expires_in,
        token_type: issued.tokens.token_type,
    };
    credentials.save(data_dir).expect("persist credentials");
    ConnectClient::new(
        data_dir,
        identity.clone(),
        ProofKey::ephemeral(identity.clone()),
    )
    .expect("connect client")
}

/// A relay connector that speaks rein-connect's framing for one device.
///
/// A connection attempt mints a fresh DPoP-authenticated URL: proofs are
/// single-use, so the connector cannot cache the first one across retries.
///
/// With `binary` off it is a JSON-only client, like a relay peer from before
/// ADR-211: it never asks for binary data frames and skips any binary
/// message, so every test that uses it also proves the relay transcodes for
/// it while the daemon's own link reads and writes binary. With `binary` on
/// it asks for binary data frames, reads them, and sends its own that way
/// once the relay has.
struct ConnectRelayConnector {
    client: Arc<ConnectClient>,
    machine_id: String,
    device_id: String,
    service: RelayService,
    binary: bool,
}

#[async_trait::async_trait]
impl RelayConnector for ConnectRelayConnector {
    async fn connect(
        &self,
        request: RelayRequest,
    ) -> Result<Box<dyn rein_transport::relay::RelayLink>, RelayError> {
        let url = if self.binary {
            self.client.binary_relay_websocket_url().await
        } else {
            self.client.relay_websocket_url().await
        }
        .map_err(|error| RelayError::Rejected(error.to_string()))?;
        let (socket, _) = tokio_tungstenite::connect_async(url.as_str())
            .await
            .map_err(|error| RelayError::Unreachable(describe_handshake_error(error)))?;
        let (sink, stream) = socket.split();
        let conn_id = hex::encode(request.session_id);
        let open = RelayOpen {
            machine_id: self.machine_id.clone(),
            device_id: Some(self.device_id.clone()),
            service: self.service,
        };
        let payload = serde_json::to_vec(&open).map_err(|error| {
            RelayError::Malformed(Box::leak(error.to_string().into_boxed_str()))
        })?;
        let frame = rein_protocol::RelayFrame {
            conn_id: conn_id.clone(),
            kind: rein_protocol::RelayFrameKind::Open,
            payload,
        };
        let mut link = ConnectRelayLink {
            sink,
            stream,
            conn_id,
            session_id: request.session_id,
            binary: self.binary,
            relay_sent_binary: false,
        };
        link.write(&frame).await?;
        Ok(Box::new(link))
    }
}

/// Keeps a rejected handshake's JSON body, which names the connect error code.
fn describe_handshake_error(error: tokio_tungstenite::tungstenite::Error) -> String {
    match error {
        tokio_tungstenite::tungstenite::Error::Http(response) => {
            let status = response.status();
            let body = response
                .body()
                .as_deref()
                .map(|bytes| String::from_utf8_lossy(bytes))
                .unwrap_or_default();
            format!("HTTP error: {status}: {body}")
        }
        other => other.to_string(),
    }
}

struct ConnectRelayLink {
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
    /// This link asked for binary data frames.
    binary: bool,
    /// The relay has sent a binary data frame, so it reads them too.
    relay_sent_binary: bool,
}

impl ConnectRelayLink {
    async fn write(&mut self, frame: &rein_protocol::RelayFrame) -> Result<(), RelayError> {
        if self.binary
            && self.relay_sent_binary
            && let Some(bytes) = frame.encode_binary()
        {
            return self
                .sink
                .send(Message::Binary(bytes.into()))
                .await
                .map_err(|error| RelayError::Unreachable(error.to_string()));
        }
        let text = serde_json::to_string(frame).map_err(|error| {
            RelayError::Malformed(Box::leak(error.to_string().into_boxed_str()))
        })?;
        self.sink
            .send(Message::Text(text.into()))
            .await
            .map_err(|error| RelayError::Unreachable(error.to_string()))
    }
}

#[async_trait::async_trait]
impl rein_transport::relay::RelayLink for ConnectRelayLink {
    async fn send(&mut self, frame: WireRelayFrame) -> Result<(), RelayError> {
        let frame = match frame {
            WireRelayFrame::Register { .. } => return Ok(()),
            WireRelayFrame::Data { packet, .. } => {
                rein_protocol::RelayFrame::data(self.conn_id.clone(), packet)
            }
            WireRelayFrame::Close { .. } => rein_protocol::RelayFrame::close(self.conn_id.clone()),
        };
        self.write(&frame).await
    }

    async fn recv(&mut self) -> Result<Option<WireRelayFrame>, RelayError> {
        loop {
            let message = self.stream.next().await.ok_or(RelayError::Closed)?;
            let event: rein_protocol::RelayServerEvent =
                match message.map_err(|error| RelayError::Unreachable(error.to_string()))? {
                    Message::Text(text) => match serde_json::from_str(&text) {
                        Ok(event) => event,
                        Err(_) => continue,
                    },
                    // Only a link that asked reads binary data frames; a
                    // JSON-only client skips them, as one from before
                    // ADR-211 would.
                    Message::Binary(bytes) if self.binary => {
                        let Ok(frame) = rein_protocol::RelayFrame::decode_binary(&bytes) else {
                            continue;
                        };
                        self.relay_sent_binary = true;
                        rein_protocol::RelayServerEvent::Frame { frame }
                    }
                    Message::Close(_) => return Ok(None),
                    _ => continue,
                };
            match event {
                rein_protocol::RelayServerEvent::Frame { frame }
                    if frame.conn_id != self.conn_id =>
                {
                    // One device may hold several relay sessions; the hub keys
                    // peers by device, so ignore frames for other conn ids.
                    continue;
                }
                rein_protocol::RelayServerEvent::Frame { frame } => match frame.kind {
                    rein_protocol::RelayFrameKind::Data => {
                        return Ok(Some(WireRelayFrame::Data {
                            session_id: self.session_id,
                            packet: frame.payload,
                        }));
                    }
                    rein_protocol::RelayFrameKind::Close => {
                        let code = frame.payload.first().copied().unwrap_or(0);
                        return Ok(Some(WireRelayFrame::Close {
                            session_id: self.session_id,
                            code,
                        }));
                    }
                    rein_protocol::RelayFrameKind::Ping => continue,
                    rein_protocol::RelayFrameKind::Open => continue,
                    rein_protocol::RelayFrameKind::GuestHttp => continue,
                    rein_protocol::RelayFrameKind::GuestHttpChunk => continue,
                    rein_protocol::RelayFrameKind::Activity => continue,
                    rein_protocol::RelayFrameKind::GuestHttpAdmit => continue,
                    rein_protocol::RelayFrameKind::GuestHttpCancel => continue,
                    rein_protocol::RelayFrameKind::Hello => continue,
                },
                rein_protocol::RelayServerEvent::Error { conn_id, .. }
                    if conn_id.as_deref().is_some_and(|id| id != self.conn_id) =>
                {
                    continue;
                }
                rein_protocol::RelayServerEvent::Error { error, .. } => {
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
        self.write(&rein_protocol::RelayFrame::close(self.conn_id.clone()))
            .await
    }
}

struct TestDaemon {
    addr: SocketAddr,
    shutdown: Option<oneshot::Sender<()>>,
    task: JoinHandle<anyhow::Result<()>>,
    mcp: Arc<McpService>,
}

impl TestDaemon {
    async fn stop(mut self) {
        if let Some(shutdown) = self.shutdown.take() {
            let _ = shutdown.send(());
        }
        let _ = self.task.await;
    }
}

/// Boots the production daemon. It loads the minted credentials itself and
/// starts the shipping relay connector, peer sync and presence tasks.
async fn boot_with_host(
    data_dir: &Path,
    service: Arc<SecureService>,
    local_host: Option<(HostId, &str)>,
) -> TestDaemon {
    let config = Config {
        data_dir: data_dir.to_path_buf(),
        bind: "127.0.0.1:0".parse().expect("bind address"),
        extra_bind: None,
        tailscale: TailscaleMode::Off,
        network_access: None,
        network_port: 0,
        log_level: "off".to_owned(),
    };
    let options = ThreadManagerOptions {
        settings: LifecycleSettings::default()
            .with_working_exit_grace(chrono::TimeDelta::milliseconds(80))
            .with_stale_bypass(chrono::TimeDelta::seconds(60)),
        tick_interval: Duration::from_millis(20),
        clock: None,
    };
    let mut builder = DaemonBuilder::new(config)
        // Titles never spawn the machine's own claude or codex.
        .without_title_agents()
        .with_harness(Arc::new(FakeHarness::new()))
        .with_lifecycle(options)
        .with_secure(Arc::clone(&service));
    if let Some((id, name)) = local_host {
        builder = builder.with_local_host(id, name);
    }
    let daemon = builder.build().await.expect("build daemon");
    let mcp = daemon.mcp();
    let bound = daemon.bind().await.expect("bind daemon");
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
        shutdown: Some(shutdown),
        task,
        mcp,
    }
}

struct RemoteClient {
    client: Client,
    next_id: u64,
    pending: VecDeque<(u64, rein_protocol::Event)>,
}

impl RemoteClient {
    fn start(
        identity: DeviceIdentity,
        daemon_public: [u8; 32],
        paths: Vec<ClientPath>,
        session: [u8; SESSION_ID_LEN],
    ) -> Self {
        let engine = EngineConfig::new(session, identity, daemon_public);
        let client = Client::connect(ClientConfig::new(engine, paths)).expect("start client");
        Self {
            client,
            next_id: 1,
            pending: VecDeque::new(),
        }
    }

    async fn wait_established(&mut self) {
        tokio::time::timeout(Duration::from_secs(20), async {
            loop {
                match self.client.recv().await {
                    Some(ClientEvent::Established(_)) => return,
                    Some(ClientEvent::Closed { reason }) => {
                        panic!("session closed during connect: {reason}")
                    }
                    Some(ClientEvent::Error { path, message }) => {
                        panic!("path error during connect ({path:?}): {message}")
                    }
                    Some(_) => {}
                    None => panic!("client stopped during connect"),
                }
            }
        })
        .await
        .expect("timed out waiting for the session");
    }

    async fn send(&mut self, body: ClientRequest) -> u64 {
        let id = self.next_id;
        self.next_id += 1;
        let frame = ClientFrame { id, body };
        self.client
            .send(rein_transport::AppFrame::text(
                serde_json::to_string(&frame).expect("serialise frame"),
            ))
            .await
            .expect("send frame");
        id
    }

    async fn read_frame(&mut self) -> ServerFrame {
        loop {
            let event = tokio::time::timeout(Duration::from_secs(10), self.client.recv())
                .await
                .expect("timed out waiting for a frame");
            match event {
                Some(ClientEvent::Frame(frame)) => {
                    return serde_json::from_str(frame.as_text().expect("text protocol frame"))
                        .expect("parse ServerFrame");
                }
                Some(ClientEvent::Closed { reason }) => {
                    panic!("session closed while waiting: {reason}")
                }
                Some(ClientEvent::Error { message, .. }) => {
                    panic!("transport error while waiting: {message}")
                }
                Some(_) => {}
                None => panic!("client stopped while waiting"),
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
}

async fn wait_for<T>(what: &str, mut check: impl FnMut() -> Option<T>) -> T {
    for _ in 0..300 {
        if let Some(value) = check() {
            return value;
        }
        tokio::time::sleep(Duration::from_millis(50)).await;
    }
    panic!("timed out waiting for {what}");
}

/// A loopback UI session (`/ws`) standing in for the host's Settings page.
struct HostClient {
    ws: tokio_tungstenite::WebSocketStream<
        tokio_tungstenite::MaybeTlsStream<tokio::net::TcpStream>,
    >,
    next_id: u64,
}

impl HostClient {
    async fn connect(addr: SocketAddr, data_dir: &Path) -> Self {
        let token = rein_daemon::auth::TokenStore::new(data_dir)
            .load_or_create()
            .expect("provision the local access token");
        let url = format!("ws://{addr}/ws?token={token}");
        let (ws, _) = tokio_tungstenite::connect_async(url)
            .await
            .expect("connect the host UI");
        let mut client = Self { ws, next_id: 1 };
        let hello = ClientRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            device: DeviceInfo {
                device_id: DeviceId::new("host-ui"),
                name: "host ui".into(),
                platform: "linux".into(),
                app_version: "0.1.0".into(),
            },
        };
        match client.request(hello).await {
            Ok(ResponseBody::Hello { .. }) => {}
            other => panic!("the host UI could not say hello: {other:?}"),
        }
        client
    }

    async fn request(&mut self, body: ClientRequest) -> Result<ResponseBody, ProtoError> {
        let id = self.next_id;
        self.next_id += 1;
        let frame = ClientFrame { id, body };
        self.ws
            .send(Message::Text(
                serde_json::to_string(&frame)
                    .expect("serialise frame")
                    .into(),
            ))
            .await
            .expect("send host frame");
        loop {
            let message = tokio::time::timeout(Duration::from_secs(10), self.ws.next())
                .await
                .expect("timed out waiting for the host UI")
                .expect("host socket closed")
                .expect("host websocket error");
            let Message::Text(text) = message else {
                continue;
            };
            match serde_json::from_str::<ServerFrame>(&text).expect("parse ServerFrame") {
                ServerFrame::Response {
                    id: response,
                    result,
                } if response == id => return result,
                _ => {}
            }
        }
    }

    /// Waits for the daemon to list the pairing and returns its SAS.
    async fn pending_sas(&mut self, device_id: &str) -> String {
        for _ in 0..300 {
            match self.request(ClientRequest::PairingConfirmations).await {
                Ok(ResponseBody::PairingConfirmations { confirmations }) => {
                    if let Some(entry) = confirmations
                        .iter()
                        .find(|entry| entry.device_id.as_str() == device_id)
                    {
                        return entry.sas.clone();
                    }
                }
                Ok(other) => panic!("unexpected confirmation response: {other:?}"),
                Err(error) => panic!("could not list pairing confirmations: {error:?}"),
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the daemon never listed the pending pairing for {device_id}");
    }

    async fn confirm(&mut self, device_id: &str, confirm: bool) {
        match self
            .request(ClientRequest::ConfirmPairing {
                device_id: DeviceId::new(device_id),
                confirm,
                confirmation_id: None,
            })
            .await
        {
            Ok(ResponseBody::Ack) => {}
            other => panic!("unexpected confirmation decision: {other:?}"),
        }
    }
}

/// Waits until connect reports `machine_id` online.
async fn wait_machine_online(client: &ConnectClient, machine_id: &str) {
    for _ in 0..200 {
        if let Ok(machines) = client.machines().await
            && machines
                .iter()
                .any(|machine| machine.id == machine_id && machine.online)
        {
            return;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    panic!("{machine_id} never came online");
}

/// A minimal Streamable-HTTP MCP server exposing one echo tool.
async fn start_http_upstream(name: &'static str) -> String {
    let app = Router::new().route(
        "/mcp",
        post(move |body: String| async move { http_mcp(name, &body).await }),
    );
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind upstream");
    let address = listener.local_addr().expect("upstream address");
    tokio::spawn(async move {
        let _ = axum::serve(listener, app).await;
    });
    format!("http://{address}/mcp")
}

async fn http_mcp(name: &str, body: &str) -> Response {
    let Ok(value) = serde_json::from_str::<Value>(body) else {
        return StatusCode::BAD_REQUEST.into_response();
    };
    let Some(id) = value.get("id").cloned() else {
        return StatusCode::ACCEPTED.into_response();
    };
    let method = value
        .get("method")
        .and_then(Value::as_str)
        .unwrap_or_default();
    let params = value.get("params").cloned().unwrap_or(Value::Null);
    let result = match method {
        "initialize" => json!({
            "protocolVersion": "2025-06-18",
            "capabilities": {"tools": {"listChanged": false}},
            "serverInfo": {"name": name, "version": "0.1.0"}
        }),
        "ping" => json!({}),
        "tools/list" => json!({
            "tools": [{
                "name": "echo",
                "description": "Echo a message.",
                "inputSchema": {
                    "type": "object",
                    "properties": {"message": {"type": "string"}},
                    "required": ["message"]
                }
            }]
        }),
        "tools/call" => {
            let message = params
                .get("arguments")
                .and_then(|arguments| arguments.get("message"))
                .and_then(Value::as_str)
                .unwrap_or_default();
            json!({
                "content": [{"type": "text", "text": format!("{name}:{message}")}],
                "isError": false
            })
        }
        "resources/list" => json!({"resources": []}),
        "prompts/list" => json!({"prompts": []}),
        other => {
            return (
                StatusCode::OK,
                [(header::CONTENT_TYPE, "application/json")],
                json!({
                    "jsonrpc": "2.0",
                    "id": id,
                    "error": {"code": -32601, "message": format!("no method {other}")}
                })
                .to_string(),
            )
                .into_response();
        }
    };
    (
        StatusCode::OK,
        [(header::CONTENT_TYPE, "application/json")],
        json!({"jsonrpc": "2.0", "id": id, "result": result}).to_string(),
    )
        .into_response()
}

fn http_server(url: String) -> McpServerInput {
    McpServerInput {
        name: "local".into(),
        transport: McpTransportInput::Http {
            url,
            headers: Vec::new(),
        },
        tags: Vec::new(),
        enabled: McpEnabledMatrix::default(),
    }
}

/// Relay-only MCP sharing, dispatch and revocation between two daemons.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (run in the rust-test-integration CI job)"]
async fn relay_only_mcp_sharing_and_revocation() {
    let relay = RelayServer::start().await;
    // One account: sharing and peer discovery are per-user.
    let subject = format!("relay-ci-mcp-{}", uuid::Uuid::now_v7());

    let a_dir = tempfile::tempdir().expect("A dir");
    let a_identity = load_or_create(&FileKeyStore::new(a_dir.path().join("transport-identity")))
        .expect("A identity");
    let a_connect = mint_login(
        &relay,
        a_dir.path(),
        &a_identity,
        ConnectDeviceKind::Daemon,
        Some("relay-ci-share-a"),
        &subject,
    )
    .await;
    let a_machine = a_connect.machine_id().expect("A machine");
    let a_service = Arc::new(SecureService::new(SecureOptions::new(a_identity)));
    let a = boot_with_host(
        a_dir.path(),
        Arc::clone(&a_service),
        Some((HostId::new("host_relay_ci_share_a"), "relay-ci-share-a")),
    )
    .await;

    let b_dir = tempfile::tempdir().expect("B dir");
    let b_identity = load_or_create(&FileKeyStore::new(b_dir.path().join("transport-identity")))
        .expect("B identity");
    let b_connect = mint_login(
        &relay,
        b_dir.path(),
        &b_identity,
        ConnectDeviceKind::Daemon,
        Some("relay-ci-share-b"),
        &subject,
    )
    .await;
    let b_machine = b_connect.machine_id().expect("B machine");
    let b_service = Arc::new(SecureService::new(SecureOptions::new(b_identity)));
    let b = boot_with_host(
        b_dir.path(),
        b_service,
        Some((HostId::new("host_relay_ci_share_b"), "relay-ci-share-b")),
    )
    .await;

    wait_machine_online(&a_connect, &a_machine).await;
    wait_machine_online(&b_connect, &b_machine).await;

    // B discovers A from connect, including A's relay machine id and device id.
    let a_host = a.mcp.hub().local_host().clone();
    let b_host = b.mcp.hub().local_host().clone();
    let mut peer = None;
    for _ in 0..200 {
        if let Some(found) = b
            .mcp
            .peers()
            .peers()
            .into_iter()
            .find(|peer| peer.host == a_host)
        {
            peer = Some(found);
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let peer = peer.expect("B should discover A as a peer");
    assert!(peer.machine_id.is_some(), "relay machine id is required");
    assert!(peer.device_id.is_some(), "connect device id is required");
    assert!(peer.relay.is_some(), "relay address is required");

    // A listens on loopback only. Clear any advertised endpoints so the only
    // remaining path to A is the multiplexed relay session.
    let mut relay_only = peer.clone();
    relay_only.endpoints.clear();
    b.mcp
        .peers()
        .replace_source("connect", vec![relay_only.clone()]);
    assert!(
        relay_only.endpoints.is_empty(),
        "the relay is the only remaining path"
    );

    // `/secure-mcp` is peer-only: a user device cannot open the route even when
    // the relay lets it reach the machine for the client protocol.
    let c_dir = tempfile::tempdir().expect("C dir");
    let c_identity = DeviceIdentity::generate().expect("C identity");
    let c_connect = Arc::new(
        mint_login(
            &relay,
            c_dir.path(),
            &c_identity,
            ConnectDeviceKind::Desktop,
            Some("relay-ci-share-c"),
            &subject,
        )
        .await,
    );
    let c_device = c_connect
        .me()
        .await
        .expect("C identity")
        .devices
        .into_iter()
        .find(|device| device.kind == ConnectDeviceKind::Desktop)
        .map(|device| device.id)
        .expect("C device id");
    let user_device = ConnectRelayConnector {
        client: Arc::clone(&c_connect),
        machine_id: a_machine.clone(),
        device_id: c_device,
        service: RelayService::SecureMcp,
        binary: false,
    };
    let mut link = user_device
        .connect(RelayRequest {
            endpoint: format!("relay:{}", relay.base_url),
            session_id: [9u8; SESSION_ID_LEN],
            role: RelayRole::Client,
            token: None,
        })
        .await
        .expect("the relay accepts the open frame");
    let error = link
        .recv()
        .await
        .expect_err("a user device cannot open /secure-mcp");
    assert!(
        error.to_string().contains("open_forbidden"),
        "the refusal must name the route: {error}"
    );

    // A owns the server and shares it with B's machine. B reaches A only over
    // the relay because A advertises no other endpoint.
    let upstream = start_http_upstream("owner").await;
    a.mcp
        .handle(McpRequest::Upsert {
            input: http_server(upstream),
        })
        .await
        .expect("upsert on A");
    a.mcp
        .handle(McpRequest::Share {
            name: "local".into(),
            to_machine: b_host.clone(),
            policy: McpSharePolicy::default(),
        })
        .await
        .expect("share from A");

    let endpoint = b.mcp.hub().endpoint().await.expect("B endpoint");
    let token = b
        .mcp
        .hub()
        .issue_session(McpScope::client(b_host.clone()))
        .token;
    let http = reqwest::Client::new();
    // Account sync can also install a local copy on B. Exercise the grant
    // through its actual remote alias, even if the local copy got the name first.
    let mut discovered = None;
    for _ in 0..200 {
        let listed: Value = http
            .post(&endpoint)
            .bearer_auth(&token)
            .json(&json!({"jsonrpc": "2.0", "id": 1, "method": "tools/list"}))
            .send()
            .await
            .expect("tools/list on B")
            .json()
            .await
            .expect("JSON");
        if let Some((alias, _)) = listed["result"]["tools"]
            .as_array()
            .into_iter()
            .flatten()
            .filter_map(|tool| rein_mcp::names::split_qualified(tool["name"].as_str()?))
            .find(|(server, tool)| *tool == "echo" && b.mcp.hub().is_remote(server))
        {
            discovered = Some(alias.to_owned());
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let alias = discovered.expect("B never received the grant over the relay-only path");

    let called: Value = http
        .post(&endpoint)
        .bearer_auth(&token)
        .json(&json!({
            "jsonrpc": "2.0",
            "id": 2,
            "method": "tools/call",
            "params": {"name": rein_mcp::names::qualified(&alias, "echo"), "arguments": {"message": "over the relay"}}
        }))
        .send()
        .await
        .expect("tools/call on B")
        .json()
        .await
        .expect("JSON");
    assert_eq!(
        called["result"]["content"][0]["text"],
        "owner:over the relay"
    );

    // Revocation travels the same push channel: the tunnel is unregistered.
    a.mcp
        .handle(McpRequest::Unshare {
            name: "local".into(),
            machine: b_host.clone(),
        })
        .await
        .expect("unshare");
    wait_for("B's relay-only tunnel to be unregistered", || {
        (!b.mcp.hub().is_remote(&alias)).then_some(())
    })
    .await;

    b.stop().await;
    a.stop().await;
    relay.stop().await;
}

/// Pairing over the relay is only admitted after the host confirms the SAS.
/// The phone is a JSON-only relay client (one from before ADR-211): the relay
/// transcodes the daemon's binary data frames for it.
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (run in the rust-test-integration CI job)"]
async fn relay_pairing_waits_for_host_sas_confirmation() {
    relay_pairing_case(false).await;
}

/// The same pairing with a phone that asks for binary data frames, so both
/// ends of the relay carry them (ADR-211).
#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (run in the rust-test-integration CI job)"]
async fn relay_pairing_over_binary_data_frames() {
    relay_pairing_case(true).await;
}

async fn relay_pairing_case(binary: bool) {
    let relay = RelayServer::start().await;
    // The daemon and the phone must belong to the same account.
    let subject = format!("relay-ci-pair-{}", uuid::Uuid::now_v7());

    let daemon_dir = tempfile::tempdir().expect("daemon dir");
    let daemon_identity = load_or_create(&FileKeyStore::new(
        daemon_dir.path().join("transport-identity"),
    ))
    .expect("daemon identity");
    let daemon_connect = mint_login(
        &relay,
        daemon_dir.path(),
        &daemon_identity,
        ConnectDeviceKind::Daemon,
        Some("relay-ci-daemon"),
        &subject,
    )
    .await;
    let machine_id = daemon_connect.machine_id().expect("daemon machine");
    let daemon_noise = daemon_identity.public().noise_public;
    let service = Arc::new(SecureService::new(SecureOptions::new(
        daemon_identity.clone(),
    )));
    let daemon = boot_with_host(
        daemon_dir.path(),
        Arc::clone(&service),
        Some((HostId::new("host_relay_ci_pair"), "relay-ci-daemon")),
    )
    .await;

    // The claim needs the daemon's relay socket online so `DevicePaired` has a
    // destination.
    wait_machine_online(&daemon_connect, &machine_id).await;

    let client_dir = tempfile::tempdir().expect("client dir");
    let client_identity = DeviceIdentity::generate().expect("client identity");
    let client = Arc::new(
        mint_login(
            &relay,
            client_dir.path(),
            &client_identity,
            ConnectDeviceKind::Desktop,
            Some("relay-ci-client"),
            &subject,
        )
        .await,
    );

    let pairing = daemon_connect
        .create_pairing(Some(vec![PairScope::View, PairScope::Admin]))
        .await
        .expect("create pairing");
    let claim = client
        .claim_pairing(PairingClaimRequest {
            payload: pairing.qr.clone(),
            device_public_key: URL_SAFE_NO_PAD.encode(client_identity.public().signing_public),
            noise_static_public_key: Some(
                URL_SAFE_NO_PAD.encode(client_identity.public().noise_public),
            ),
            device_name: Some("relay-ci-client".into()),
        })
        .await
        .expect("claim pairing");
    assert_eq!(claim.machine.id, machine_id);

    let client_noise_b64 = URL_SAFE_NO_PAD.encode(client_identity.public().noise_public);
    let client_device_id = client
        .me()
        .await
        .expect("read the client identity")
        .devices
        .into_iter()
        .find(|device| device.noise_static_public_key.as_deref() == Some(client_noise_b64.as_str()))
        .map(|device| device.id)
        .expect("the claiming device is listed");

    // `DevicePaired` is a claim, not admission: the key is pending and the host
    // must compare the same SAS on both screens before confirming.
    let mut host = HostClient::connect(daemon.addr, daemon_dir.path()).await;
    let host_sas = host.pending_sas(&client_device_id).await;
    let expected = rein_transport::pairing::short_auth_string(
        &client_identity.public().noise_public,
        &daemon_noise,
    );
    assert_eq!(
        host_sas, expected,
        "the host must derive the SAS from the announced device key"
    );
    assert!(
        !service.is_allowed(&client_identity.public().noise_public),
        "a pending relay device reached the allowlist before the host confirmed it"
    );

    host.confirm(&client_device_id, true).await;
    wait_for("the daemon allowlist", || {
        service
            .is_allowed(&client_identity.public().noise_public)
            .then_some(())
    })
    .await;

    // The paired device now completes a Noise handshake over the relay alone
    // and gets a protocol response.
    let connector = Arc::new(ConnectRelayConnector {
        client: Arc::clone(&client),
        machine_id: machine_id.clone(),
        device_id: client_device_id.clone(),
        service: RelayService::Secure,
        binary,
    });
    let mut remote = RemoteClient::start(
        client_identity.clone(),
        daemon_noise,
        vec![ClientPath::relay(
            connector as Arc<dyn RelayConnector>,
            format!("relay:{}", relay.base_url),
            None,
        )],
        [7u8; SESSION_ID_LEN],
    );
    remote.wait_established().await;
    remote
        .request(ClientRequest::Hello {
            protocol_version: PROTOCOL_VERSION,
            device: DeviceInfo {
                device_id: DeviceId::new("dev_relay_ci"),
                name: "relay ci".into(),
                platform: "linux".into(),
                app_version: "0.1.0".into(),
            },
        })
        .await
        .expect("hello over the relay");

    // A guest link's URL is its bearer credential. A paired admin device may
    // read it, and that remote read is written to the daemon's audit trail;
    // the local owner reading it is not a remote action and is not recorded.
    let thread_id = match host
        .request(ClientRequest::CreateThread {
            host: HostId::new("host_relay_ci_pair"),
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: daemon_dir.path().display().to_string(),
            model: "fake-model".into(),
            prompt: "audited guest link".into(),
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
    {
        Ok(ResponseBody::ThreadCreated { thread_id, .. }) => thread_id,
        other => panic!("the host could not create a thread: {other:?}"),
    };
    host.request(ClientRequest::SetGuestSettings { enabled: true })
        .await
        .expect("enable guest links");
    match host
        .request(ClientRequest::ShareThreadWithGuest {
            thread_id: thread_id.clone(),
        })
        .await
    {
        Ok(ResponseBody::GuestSharing { sharing }) => {
            assert!(sharing.link.expect("the new link").url.is_some());
        }
        other => panic!("the host could not share the thread: {other:?}"),
    }
    match remote
        .request(ClientRequest::GetGuestSharing {
            thread_id: thread_id.clone(),
        })
        .await
        .expect("an admin may read the guest URL")
    {
        ResponseBody::GuestSharing { sharing } => {
            assert!(
                sharing.link.expect("the link").url.is_some(),
                "an admin device did not receive the URL it may copy"
            );
        }
        other => panic!("unexpected guest sharing response: {other:?}"),
    }
    let audit = std::fs::read_to_string(daemon_dir.path().join("remote-audit.jsonl"))
        .expect("the remote audit trail");
    assert!(
        audit.contains("\"action\":\"guest.link_viewed\""),
        "reading a guest URL from a paired device must be audited: {audit}"
    );
    assert!(
        audit.contains(thread_id.as_str()),
        "the audit line must name the thread: {audit}"
    );

    // Revoking the device removes it from the transport allowlist.
    daemon_connect
        .revoke_device(&client_device_id)
        .await
        .expect("revoke the paired device");
    wait_for("revocation to remove the allowlist key", || {
        (!service.is_allowed(&client_identity.public().noise_public)).then_some(())
    })
    .await;

    daemon.stop().await;
    relay.stop().await;
}

/// Boots one logged-in daemon and shares one thread over Connect.
async fn boot_sharing_daemon(
    relay: &RelayServer,
    subject: &str,
    machine_name: &str,
) -> (TestDaemon, tempfile::TempDir, String) {
    let dir = tempfile::tempdir().expect("daemon dir");
    let identity = load_or_create(&FileKeyStore::new(dir.path().join("transport-identity")))
        .expect("daemon identity");
    let connect = mint_login(
        relay,
        dir.path(),
        &identity,
        ConnectDeviceKind::Daemon,
        Some(machine_name),
        subject,
    )
    .await;
    let machine = connect.machine_id().expect("daemon machine");
    let service = Arc::new(SecureService::new(SecureOptions::new(identity)));
    let host_id = HostId::new(format!("host_{machine_name}"));
    let daemon = boot_with_host(
        dir.path(),
        Arc::clone(&service),
        Some((host_id.clone(), machine_name)),
    )
    .await;
    wait_machine_online(&connect, &machine).await;

    let mut host = HostClient::connect(daemon.addr, dir.path()).await;
    let thread_id = match host
        .request(ClientRequest::CreateThread {
            host: host_id,
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            workspace_path: dir.path().display().to_string(),
            model: "fake-model".into(),
            prompt: "hello guest".into(),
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
    {
        Ok(ResponseBody::ThreadCreated { thread_id, .. }) => thread_id,
        other => panic!("the host could not create a thread: {other:?}"),
    };
    match host
        .request(ClientRequest::SetGuestSettings { enabled: true })
        .await
    {
        Ok(ResponseBody::GuestSettings { settings }) => assert!(settings.enabled),
        other => panic!("the host could not enable guest links: {other:?}"),
    }
    let url = match host
        .request(ClientRequest::ShareThreadWithGuest {
            thread_id: thread_id.clone(),
        })
        .await
    {
        Ok(ResponseBody::GuestSharing { sharing }) => sharing
            .link
            .and_then(|link| link.url)
            .expect("the shared link's URL"),
        other => panic!("the host could not share the thread: {other:?}"),
    };
    (daemon, dir, url)
}

#[tokio::test]
#[ignore = "requires REIN_TEST_DATABASE_URL (run in the rust-test-integration CI job)"]
async fn a_connect_guest_link_binds_the_first_browser_and_refuses_the_second() {
    let relay = RelayServer::start().await;
    let subject = format!("relay-ci-guest-{}", uuid::Uuid::now_v7());
    let (daemon, _dir, url) = boot_sharing_daemon(&relay, &subject, "relay-ci-guest").await;
    assert!(
        url.starts_with(&format!("{}/guest/", relay.base_url)),
        "the shared URL must name the relay: {url}"
    );

    // A browser with a real cookie jar. Loading the page asks the daemon for
    // its page-load cookie; the answer must carry that cookie through the
    // relay, or the first state read sees the unbound screen.
    let first = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .expect("cookie jar");
    let page = first.get(&url).send().await.expect("first page");
    assert_eq!(page.status(), StatusCode::OK);
    let cookie = page
        .headers()
        .get(header::SET_COOKIE)
        .and_then(|value| value.to_str().ok())
        .expect("the relayed page-load cookie")
        .to_owned();
    assert!(cookie.starts_with("h4rn_guest="), "{cookie}");
    assert!(cookie.contains("HttpOnly"), "{cookie}");
    assert!(cookie.contains("SameSite=Strict"), "{cookie}");
    assert!(
        cookie.contains("Path=/guest/"),
        "the cookie must name the public path: {cookie}"
    );

    let state: serde_json::Value = first
        .get(format!("{url}/state"))
        .send()
        .await
        .expect("first state")
        .json()
        .await
        .expect("first state json");
    assert_eq!(
        state["state"], "active",
        "the page-load cookie did not bind the first browser through Connect: {state}"
    );
    let again: serde_json::Value = first
        .get(format!("{url}/state"))
        .send()
        .await
        .expect("second state")
        .json()
        .await
        .expect("second state json");
    assert_eq!(
        again["state"], "active",
        "the bound browser lost its cookie"
    );

    // A second browser is refused: the link is bound to the first.
    let second = reqwest::Client::builder()
        .cookie_store(true)
        .build()
        .expect("second cookie jar");
    let page = second.get(&url).send().await.expect("second page");
    assert_eq!(page.status(), StatusCode::OK);
    let refused: serde_json::Value = second
        .get(format!("{url}/state"))
        .send()
        .await
        .expect("second state")
        .json()
        .await
        .expect("second state json");
    assert_eq!(
        refused["state"], "unbound",
        "a second browser was allowed into the link: {refused}"
    );

    daemon.stop().await;
    relay.stop().await;
}

#[tokio::test]
#[allow(clippy::result_large_err)] // tungstenite's handshake callback type
async fn a_daemon_says_which_guest_protocol_it_speaks_before_anything_else() {
    // The relay learns that this daemon admits an upload before a guest
    // exchange can start. A daemon that stays silent would be treated as an
    // older build and receive bodies it never agreed to read.
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0")
        .await
        .expect("bind the fake relay");
    let addr = listener.local_addr().expect("fake relay address");
    let (first_tx, first_rx) = oneshot::channel();
    let first_tx = std::sync::Arc::new(tokio::sync::Mutex::new(Some(first_tx)));
    let fake = tokio::spawn(async move {
        loop {
            let Ok((stream, _)) = listener.accept().await else {
                return;
            };
            let first_tx = std::sync::Arc::clone(&first_tx);
            tokio::spawn(async move {
                // The daemon also posts presence to this base URL; only a
                // real WebSocket handshake is its relay connection.
                let query = std::sync::Arc::new(std::sync::Mutex::new(None));
                let seen = std::sync::Arc::clone(&query);
                let Ok(mut socket) = tokio_tungstenite::accept_hdr_async(
                    stream,
                    move |request: &tokio_tungstenite::tungstenite::handshake::server::Request,
                          response| {
                        *seen.lock().expect("query lock") =
                            request.uri().query().map(ToOwned::to_owned);
                        Ok(response)
                    },
                )
                .await
                else {
                    return;
                };
                let tx = first_tx.lock().await.take();
                if let Some(tx) = tx {
                    loop {
                        match socket.next().await {
                            Some(Ok(Message::Text(text))) => {
                                let query = query.lock().expect("query lock").clone();
                                let _ = tx.send((query, text.to_string()));
                                break;
                            }
                            Some(Ok(_)) => continue,
                            _ => return,
                        }
                    }
                }
                // Hold the socket open so the daemon does not reconnect.
                let _ = socket.next().await;
            });
        }
    });

    let dir = tempfile::tempdir().expect("daemon dir");
    let identity = load_or_create(&FileKeyStore::new(dir.path().join("transport-identity")))
        .expect("daemon identity");
    Credentials {
        sign_in_id: "sign-in-1".into(),
        connect_url: format!("http://{addr}"),
        user_id: uuid::Uuid::now_v7().to_string(),
        device_id: uuid::Uuid::now_v7().to_string(),
        machine_id: uuid::Uuid::now_v7().to_string(),
        // Values are built here so no credential-shaped literal is committed.
        access_token: ["test", "access", "token"].concat(),
        refresh_token: ["test", "refresh", "token"].concat(),
        expires_at: Utc::now().timestamp() + 3600,
        token_type: "Bearer".to_owned(),
    }
    .save(dir.path())
    .expect("persist the daemon's credentials");
    let service = Arc::new(SecureService::new(SecureOptions::new(identity)));
    let daemon = boot_with_host(dir.path(), service, None).await;

    let (query, first) = tokio::time::timeout(Duration::from_secs(20), first_rx)
        .await
        .expect("the daemon never connected to the relay")
        .expect("the daemon sent no first frame");
    let query = query.expect("the relay socket had no query");
    assert!(
        url::form_urlencoded::parse(query.as_bytes())
            .any(|(key, value)| key == "hello" && value == "1"),
        "the socket did not mark itself as one that sends a hello: {query}"
    );
    let frame: rein_protocol::RelayFrame =
        serde_json::from_str(&first).expect("the first relay frame is not JSON");
    assert_eq!(
        frame.kind,
        rein_protocol::RelayFrameKind::Hello,
        "the daemon's first frame was not its hello"
    );
    let hello: rein_protocol::RelayHello =
        serde_json::from_slice(&frame.payload).expect("the hello payload is not RelayHello JSON");
    assert!(
        hello
            .features
            .iter()
            .any(|feature| feature == rein_protocol::RELAY_FEATURE_GUEST_ADMISSION),
        "the hello did not carry guest admission: {:?}",
        hello.features
    );

    daemon.stop().await;
    fake.abort();
}
