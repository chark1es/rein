//! The native asynchronous client adapter.
//!
//! [`TransportEngine`] is a synchronous state machine; this module wires it to
//! real sockets. One task supervises the engine and one task owns each path, so
//! a stalled or closed socket can never block the others.
//!
//! The supervisor is deliberately thin: every protocol decision (handshake,
//! retransmit, path choice, hysteresis) lives in [`TransportEngine`]. That is
//! what lets the same logic run in the browser through the wasm wrapper.

use std::collections::BTreeMap;
use std::sync::Arc;
use std::time::{Duration, Instant};

use futures::{SinkExt, StreamExt};
use rein_protocol::{TransportPathKind, TransportSessionState, TransportStatus};
use tokio::sync::mpsc;
use tokio::task::JoinHandle;
use tokio_tungstenite::tungstenite::Message;
use tokio_tungstenite::tungstenite::client::IntoClientRequest;
use tokio_tungstenite::tungstenite::http::header::{HeaderName, HeaderValue};

use crate::engine::{
    Effect, EngineConfig, EngineError, PathId, PathSpec, RELAY_RESTARTING_DETAIL, TransportEngine,
};
use crate::relay::{RelayConnector, RelayError, RelayFrame, RelayRequest, RelayRole};
use crate::session::{AppFrame, ResumeTicket};
use crate::wire::{HANDSHAKE_UPGRADE_HEADER, SessionId, TOKEN_LEN};

/// How a candidate path is opened.
#[derive(Clone)]
pub enum PathLink {
    /// A WebSocket URL, `ws://` on loopback or `wss:///secure` remotely.
    WebSocket {
        /// Destination URL.
        url: String,
    },
    /// A connection through an rein-connect relay.
    Relay {
        /// Connector that owns the relay's wire protocol.
        connector: Arc<dyn RelayConnector>,
        /// Resume token the relay may require for the daemon side.
        token: Option<[u8; TOKEN_LEN]>,
    },
}

/// One candidate path to probe in parallel with the others.
#[derive(Clone)]
pub struct ClientPath {
    /// Physical kind, which drives preference.
    pub kind: TransportPathKind,
    /// Endpoint shown in the status bar.
    pub endpoint: String,
    /// How to open the socket.
    pub link: PathLink,
}

impl ClientPath {
    /// A direct or Tailscale WebSocket path.
    pub fn websocket(kind: TransportPathKind, url: impl Into<String>) -> Self {
        let url = url.into();
        Self {
            kind,
            endpoint: url.clone(),
            link: PathLink::WebSocket { url },
        }
    }

    /// A relay path through `connector`.
    pub fn relay(
        connector: Arc<dyn RelayConnector>,
        endpoint: impl Into<String>,
        token: Option<[u8; TOKEN_LEN]>,
    ) -> Self {
        let endpoint = endpoint.into();
        Self {
            kind: TransportPathKind::Relay,
            endpoint,
            link: PathLink::Relay { connector, token },
        }
    }
}

/// Client configuration: one engine plus every candidate path.
pub struct ClientConfig {
    /// Engine tuning, identity, session id and pinned daemon key.
    pub engine: EngineConfig,
    /// Paths to probe in parallel.
    pub paths: Vec<ClientPath>,
    /// The shortest gap between two engine ticks. The supervisor otherwise
    /// sleeps until [`TransportEngine::next_deadline`], so an idle session
    /// does not wake on a timer.
    pub tick: Duration,
}

impl ClientConfig {
    /// A config whose ticks are at least 25 ms apart.
    pub fn new(engine: EngineConfig, paths: Vec<ClientPath>) -> Self {
        Self {
            engine,
            paths,
            tick: Duration::from_millis(25),
        }
    }
}

/// Something the application should react to.
#[derive(Clone, Debug)]
pub enum ClientEvent {
    /// A protocol frame arrived and was reassembled.
    Frame(AppFrame),
    /// Transport state changed; surface it to the UI.
    Status(TransportStatus),
    /// The session is established; persist the ticket for a reconnect.
    Established(ResumeTicket),
    /// The session ended and will not recover on its own.
    Closed {
        /// Human-readable reason.
        reason: String,
    },
    /// A path failed or a command was rejected; the session may still be up.
    Error {
        /// Path that failed, when the failure is path-local.
        path: Option<PathId>,
        /// Human-readable reason.
        message: String,
    },
}

/// A running native client.
pub struct Client {
    commands: mpsc::Sender<ClientCommand>,
    events: mpsc::Receiver<ClientEvent>,
    join: JoinHandle<()>,
    session_id: SessionId,
}

impl Client {
    /// Starts the client and returns immediately.
    ///
    /// Progress is reported through [`Client::recv`]: the first
    /// [`ClientEvent::Established`] means the session is usable.
    pub fn connect(config: ClientConfig) -> Result<Self, ClientError> {
        let mut engine = TransportEngine::new(config.engine)?;
        engine.enable_native_relay_pacing();
        let session_id = *engine.session_id();
        let (commands_tx, commands_rx) = mpsc::channel(64);
        let (events_tx, events_rx) = mpsc::channel(256);
        let join = tokio::spawn(supervise(
            engine,
            config.paths,
            commands_rx,
            events_tx,
            config.tick,
        ));
        Ok(Self {
            commands: commands_tx,
            events: events_rx,
            join,
            session_id,
        })
    }

    /// Logical session id.
    pub fn session_id(&self) -> SessionId {
        self.session_id
    }

    /// Logical session id as hex.
    pub fn session_id_hex(&self) -> String {
        hex::encode(self.session_id)
    }

    /// Queues one application frame.
    pub async fn send(&self, frame: AppFrame) -> Result<(), ClientError> {
        self.commands
            .send(ClientCommand::Send(frame))
            .await
            .map_err(|_| ClientError::Closed)
    }

    /// Waits for the next event, or `None` once the supervisor stopped.
    pub async fn recv(&mut self) -> Option<ClientEvent> {
        self.events.recv().await
    }

    /// Returns the next event without waiting.
    pub fn try_recv(&mut self) -> Result<ClientEvent, mpsc::error::TryRecvError> {
        self.events.try_recv()
    }

    /// Probes every path now and re-dials failed ones without waiting for
    /// their backoff; see [`TransportEngine::redial_now`]. Call it when the
    /// device wakes or its network changes.
    pub async fn redial_now(&self) -> Result<(), ClientError> {
        self.commands
            .send(ClientCommand::RedialNow)
            .await
            .map_err(|_| ClientError::Closed)
    }

    /// Closes the session and waits for the supervisor to finish.
    pub async fn close(mut self) {
        let _ = self.commands.send(ClientCommand::Close).await;
        let _ = (&mut self.join).await;
    }
}

/// Client startup and lifecycle failures.
#[derive(Debug, thiserror::Error)]
pub enum ClientError {
    /// The engine rejected its configuration.
    #[error(transparent)]
    Engine(#[from] EngineError),
    /// A relay connector failed.
    #[error(transparent)]
    Relay(#[from] RelayError),
    /// The supervisor already stopped.
    #[error("the transport client is closed")]
    Closed,
}

enum ClientCommand {
    Send(AppFrame),
    RedialNow,
    Close,
}

enum PathCommand {
    Send(Vec<u8>),
    Close,
}

/// Which socket of a path an event came from. A re-dial replaces the socket
/// and bumps the generation, so a late event from the old one is ignored.
type Generation = u64;

enum PathEvent {
    Opened(PathId, Generation),
    HandshakeSent(PathId, Generation),
    HandshakeRtt(PathId, Generation, u32),
    Message(PathId, Generation, Vec<u8>),
    Closed(PathId, Generation, String),
}

/// One path's current socket task.
struct PathTask {
    spec: ClientPath,
    generation: Generation,
    sender: mpsc::Sender<PathCommand>,
    task: JoinHandle<()>,
}

impl PathTask {
    fn spawn(
        id: PathId,
        generation: Generation,
        session_id: SessionId,
        spec: ClientPath,
        initial_handshake: Option<Vec<u8>>,
        events: mpsc::Sender<PathEvent>,
    ) -> Self {
        let (sender, receiver) = mpsc::channel(64);
        let task = tokio::spawn(run_path(
            id,
            generation,
            session_id,
            spec.clone(),
            initial_handshake,
            receiver,
            events,
        ));
        Self {
            spec,
            generation,
            sender,
            task,
        }
    }
}

fn prepare_upgrade_packet(
    engine: &mut TransportEngine,
    id: PathId,
    spec: &ClientPath,
    now_ms: u64,
) -> Option<Vec<u8>> {
    match spec.link {
        PathLink::WebSocket { .. } => engine.prepare_upgrade_handshake(id, now_ms).ok(),
        PathLink::Relay { .. } => None,
    }
}

async fn supervise(
    mut engine: TransportEngine,
    paths: Vec<ClientPath>,
    mut commands: mpsc::Receiver<ClientCommand>,
    events: mpsc::Sender<ClientEvent>,
    tick: Duration,
) {
    // The engine and sleep_until must use the same monotonic clock.
    let start = tokio::time::Instant::now();
    let now = || start.elapsed().as_millis() as u64;
    let session_id = *engine.session_id();
    let (path_tx, mut path_rx) = mpsc::channel(256);
    let mut tasks: BTreeMap<PathId, PathTask> = BTreeMap::new();

    for path in paths {
        let id = engine.add_path(PathSpec {
            kind: path.kind,
            endpoint: path.endpoint.clone(),
        });
        let initial_handshake = prepare_upgrade_packet(&mut engine, id, &path, now());
        tasks.insert(
            id,
            PathTask::spawn(id, 0, session_id, path, initial_handshake, path_tx.clone()),
        );
    }

    // The engine says when it next has work; sleep until then, but never tick
    // closer together than `tick`, so a deadline that keeps landing in the
    // past cannot spin.
    let mut last_tick = 0u64;
    let mut open = true;

    if !emit_status(&mut engine, &events).await {
        open = false;
    }

    while open {
        let wake = {
            let current = now();
            let floor = last_tick.saturating_add(tick.as_millis() as u64);
            // A closed engine has no deadline; the loop is about to end.
            let due = engine.next_deadline(current).unwrap_or(current + 60_000);
            start + Duration::from_millis(due.max(floor))
        };
        tokio::select! {
            event = path_rx.recv() => {
                let Some(event) = event else { break; };
                let now = now();
                let current = |id: PathId, generation: Generation| {
                    tasks.get(&id).is_some_and(|task| task.generation == generation)
                };
                let result = match event {
                    PathEvent::Opened(id, generation) if current(id, generation) => {
                        engine.on_path_open(id, now)
                    }
                    PathEvent::HandshakeSent(id, generation) if current(id, generation) => {
                        engine.note_handshake_sent(id, now);
                        Ok(Vec::new())
                    }
                    PathEvent::HandshakeRtt(id, generation, rtt_ms) if current(id, generation) => {
                        engine.seed_path_rtt(id, rtt_ms);
                        Ok(Vec::new())
                    }
                    PathEvent::Message(id, generation, bytes) if current(id, generation) => {
                        engine.on_packet(id, &bytes, now)
                    }
                    PathEvent::Closed(id, generation, reason)
                        if current(id, generation) && reason == RELAY_RESTARTING_DETAIL =>
                    {
                        // Not a failure: re-dial after 0-3 s, no backoff.
                        Ok(engine.on_path_restarting(id, now))
                    }
                    PathEvent::Closed(id, generation, reason) if current(id, generation) => {
                        if !reason.is_empty() {
                            let _ = events.try_send(ClientEvent::Error {
                                path: Some(id),
                                message: reason,
                            });
                        }
                        Ok(engine.on_path_closed(id, now))
                    }
                    // An event from a socket a re-dial already replaced.
                    _ => Ok(Vec::new()),
                };
                match result {
                    Ok(effects) => {
                        open = apply(
                            &mut engine,
                            now,
                            effects,
                            &mut tasks,
                            session_id,
                            &path_tx,
                            &events,
                        )
                        .await;
                        // The supervisor keeps a sender for re-dials, so the
                        // event channel never closes on its own. An offline
                        // engine (every path failed before a session existed,
                        // or the session ended) re-dials nothing: stop.
                        if engine.state() == TransportSessionState::Offline {
                            open = false;
                        }
                    }
                    Err(error) => {
                        let _ = events
                            .try_send(ClientEvent::Error {
                                path: None,
                                message: error.to_string(),
                            })
                            .is_ok();
                    }
                }
            }
            command = commands.recv() => {
                match command {
                    Some(ClientCommand::Send(frame)) => {
                        let current = now();
                        match engine.send(frame, current) {
                            Ok(effects) => {
                                open = apply(
                                    &mut engine,
                                    current,
                                    effects,
                                    &mut tasks,
                                    session_id,
                                    &path_tx,
                                    &events,
                                )
                                .await;
                            }
                            Err(error) => {
                                let _ = events.try_send(ClientEvent::Error {
                                    path: None,
                                    message: error.to_string(),
                                });
                            }
                        }
                    }
                    Some(ClientCommand::RedialNow) => {
                        let current = now();
                        let effects = engine.redial_now(current);
                        open = apply(
                            &mut engine,
                            current,
                            effects,
                            &mut tasks,
                            session_id,
                            &path_tx,
                            &events,
                        )
                        .await;
                    }
                    Some(ClientCommand::Close) | None => {
                        let current = now();
                        let effects = engine.close(current);
                        let _ = apply(
                            &mut engine,
                            current,
                            effects,
                            &mut tasks,
                            session_id,
                            &path_tx,
                            &events,
                        )
                        .await;
                        break;
                    }
                }
            }
            _ = tokio::time::sleep_until(wake) => {
                last_tick = now();
                let effects = engine.tick(last_tick);
                open = apply(
                    &mut engine,
                    last_tick,
                    effects,
                    &mut tasks,
                    session_id,
                    &path_tx,
                    &events,
                )
                .await
                    && engine.state() != TransportSessionState::Offline;
            }
        }
    }

    for task in tasks.values() {
        let _ = task.sender.send(PathCommand::Close).await;
    }
    for (_, task) in tasks {
        task.task.abort();
    }
    let _ = events
        .send(ClientEvent::Closed {
            reason: "transport client stopped".into(),
        })
        .await;
}

async fn emit_status(engine: &mut TransportEngine, events: &mpsc::Sender<ClientEvent>) -> bool {
    events
        .send(ClientEvent::Status(engine.status()))
        .await
        .is_ok()
}

/// Applies engine effects. Returns `false` when the session is over.
async fn apply(
    engine: &mut TransportEngine,
    now_ms: u64,
    effects: Vec<Effect>,
    tasks: &mut BTreeMap<PathId, PathTask>,
    session_id: SessionId,
    path_events: &mpsc::Sender<PathEvent>,
    events: &mpsc::Sender<ClientEvent>,
) -> bool {
    let mut open = true;
    for effect in effects {
        match effect {
            Effect::Send { path, packet } => {
                if let Some(task) = tasks.get(&path)
                    && task.sender.send(PathCommand::Send(packet)).await.is_err()
                {
                    // The path task already exited; its `Closed` event will make
                    // the engine fail the path.
                }
            }
            Effect::Redial { path } => {
                if let Some(old) = tasks.remove(&path) {
                    // Replace the socket: stop the old task first so it can
                    // never write a packet for the new channel.
                    old.task.abort();
                    let generation = old.generation + 1;
                    let initial_handshake = prepare_upgrade_packet(engine, path, &old.spec, now_ms);
                    tasks.insert(
                        path,
                        PathTask::spawn(
                            path,
                            generation,
                            session_id,
                            old.spec,
                            initial_handshake,
                            path_events.clone(),
                        ),
                    );
                }
            }
            Effect::Frame(frame) => {
                if events.send(ClientEvent::Frame(frame)).await.is_err() {
                    open = false;
                }
            }
            Effect::Status(status) => {
                if events.send(ClientEvent::Status(status)).await.is_err() {
                    open = false;
                }
            }
            Effect::Established(ticket) => {
                if events.send(ClientEvent::Established(ticket)).await.is_err() {
                    open = false;
                }
            }
            Effect::Closed { reason } => {
                let _ = events.send(ClientEvent::Closed { reason }).await;
                open = false;
            }
        }
    }
    open
}

async fn run_path(
    id: PathId,
    generation: Generation,
    session_id: SessionId,
    path: ClientPath,
    initial_handshake: Option<Vec<u8>>,
    mut commands: mpsc::Receiver<PathCommand>,
    events: mpsc::Sender<PathEvent>,
) {
    let reason = match path.link {
        PathLink::WebSocket { url } => {
            run_websocket(
                id,
                generation,
                url,
                initial_handshake,
                &mut commands,
                &events,
            )
            .await
        }
        PathLink::Relay { connector, token } => {
            run_relay(
                id,
                generation,
                session_id,
                connector,
                token,
                path.endpoint,
                &mut commands,
                &events,
            )
            .await
        }
    };
    let _ = events.send(PathEvent::Closed(id, generation, reason)).await;
}

async fn run_websocket(
    id: PathId,
    generation: Generation,
    url: String,
    initial_handshake: Option<Vec<u8>>,
    commands: &mut mpsc::Receiver<PathCommand>,
    events: &mpsc::Sender<PathEvent>,
) -> String {
    let mut request = match url.as_str().into_client_request() {
        Ok(request) => request,
        Err(error) => return format!("WebSocket {url} invalid request: {error}"),
    };
    if let Some(packet) = initial_handshake.as_deref()
        && let Ok(value) = HeaderValue::from_str(&hex::encode(packet))
    {
        request
            .headers_mut()
            .insert(HeaderName::from_static(HANDSHAKE_UPGRADE_HEADER), value);
    }
    let is_tls = request
        .uri()
        .scheme_str()
        .is_some_and(|scheme| scheme.eq_ignore_ascii_case("wss"));
    let Some(raw_host) = request.uri().host() else {
        return format!("WebSocket {url} missing host");
    };
    let host = raw_host
        .strip_prefix('[')
        .and_then(|value| value.strip_suffix(']'))
        .unwrap_or(raw_host)
        .to_owned();
    let port = request
        .uri()
        .port_u16()
        .unwrap_or(if is_tls { 443 } else { 80 });
    let tcp_started = Instant::now();
    let tcp = match tokio::net::TcpStream::connect((host.as_str(), port)).await {
        Ok(stream) => stream,
        Err(error) => return format!("WebSocket {url} failed: {error}"),
    };
    let tcp_rtt = tcp_started.elapsed();
    let _ = tcp.set_nodelay(true);
    let upgrade_started = Instant::now();
    let (socket, response) =
        match tokio_tungstenite::client_async_tls_with_config(request, tcp, None, None).await {
            Ok(connected) => connected,
            Err(error) => return format!("WebSocket {url} failed: {error}"),
        };
    let upgrade_rtt = upgrade_started.elapsed();
    let (mut sink, mut stream) = socket.split();
    if let Some(packet) = initial_handshake {
        let server_accepted = response
            .headers()
            .get(HANDSHAKE_UPGRADE_HEADER)
            .is_some_and(|value| value.as_bytes() == b"1");
        if server_accepted {
            // Seed a true 1-RTT sample: HTTP upgrade + Noise on `ws://`, or
            // TCP SYN/SYN-ACK on `wss://` (excluding the extra TLS RTT).
            let rtt_sample = if is_tls { tcp_rtt } else { upgrade_rtt };
            let rtt_ms = rtt_sample.as_millis().clamp(1, u32::MAX as u128) as u32;
            let _ = events
                .send(PathEvent::HandshakeRtt(id, generation, rtt_ms))
                .await;
        } else {
            let _ = events.send(PathEvent::HandshakeSent(id, generation)).await;
            if let Err(error) = sink.send(Message::Binary(packet.into())).await {
                return format!("WebSocket write failed: {error}");
            }
        }
    } else if events
        .send(PathEvent::Opened(id, generation))
        .await
        .is_err()
    {
        return "transport stopped".into();
    }
    loop {
        tokio::select! {
            command = commands.recv() => {
                match command {
                    Some(PathCommand::Send(bytes)) => {
                        if let Err(error) = sink.send(Message::Binary(bytes.into())).await {
                            return format!("WebSocket write failed: {error}");
                        }
                    }
                    Some(PathCommand::Close) | None => {
                        let _ = sink.close().await;
                        return String::new();
                    }
                }
            }
            message = stream.next() => {
                match message {
                    Some(Ok(Message::Binary(bytes))) => {
                        if events.send(PathEvent::Message(id, generation, bytes.to_vec())).await.is_err() {
                            return "transport stopped".into();
                        }
                    }
                    Some(Ok(Message::Close(_))) | None => return "WebSocket closed".into(),
                    // The secure route only speaks binary; text is a protocol
                    // error, not a frame. Ignoring it keeps ping/pong flowing.
                    Some(Ok(_)) => {}
                    Some(Err(error)) => return format!("WebSocket read failed: {error}"),
                }
            }
        }
    }
}

#[allow(clippy::too_many_arguments)]
async fn run_relay(
    id: PathId,
    generation: Generation,
    session_id: SessionId,
    connector: Arc<dyn RelayConnector>,
    token: Option<[u8; TOKEN_LEN]>,
    endpoint: String,
    commands: &mut mpsc::Receiver<PathCommand>,
    events: &mpsc::Sender<PathEvent>,
) -> String {
    let mut link = match connector
        .connect(RelayRequest {
            endpoint: endpoint.clone(),
            session_id,
            role: RelayRole::Client,
            token,
        })
        .await
    {
        Ok(link) => link,
        Err(RelayError::Restarting) => return RELAY_RESTARTING_DETAIL.into(),
        Err(error) => return format!("relay {endpoint} failed: {error}"),
    };
    if events
        .send(PathEvent::Opened(id, generation))
        .await
        .is_err()
    {
        return "transport stopped".into();
    }
    loop {
        tokio::select! {
            command = commands.recv() => {
                match command {
                    Some(PathCommand::Send(bytes)) => {
                        if let Err(error) = link
                            .send(RelayFrame::Data {
                                session_id,
                                packet: bytes,
                            })
                            .await
                        {
                            return format!("relay write failed: {error}");
                        }
                    }
                    Some(PathCommand::Close) | None => {
                        let _ = link.close().await;
                        return String::new();
                    }
                }
            }
            frame = link.recv() => {
                match frame {
                    Ok(Some(RelayFrame::Data { packet, .. })) => {
                        if events.send(PathEvent::Message(id, generation, packet)).await.is_err() {
                            return "transport stopped".into();
                        }
                    }
                    Ok(Some(RelayFrame::Close { code, .. })) => {
                        return format!("relay closed the path ({code})");
                    }
                    Ok(Some(RelayFrame::Register { .. })) => {}
                    Ok(None) => return "relay closed the path".into(),
                    Err(RelayError::Restarting) => return RELAY_RESTARTING_DETAIL.into(),
                    Err(error) => return format!("relay read failed: {error}"),
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::DeviceIdentity;
    use crate::relay::{MockRelayConnector, MockRelayLink, RelayLink};
    use crate::server::{AcceptOutcome, Link, LinkError, SecureOptions, SecureService};

    struct RestartingRelay;

    #[async_trait::async_trait]
    impl RelayConnector for RestartingRelay {
        async fn connect(
            &self,
            _request: RelayRequest,
        ) -> Result<Box<dyn crate::relay::RelayLink>, RelayError> {
            Err(RelayError::Restarting)
        }
    }

    #[tokio::test]
    async fn a_restarting_relay_is_reported_as_such_not_as_a_failure() {
        let daemon = DeviceIdentity::generate().unwrap();
        let client = DeviceIdentity::generate().unwrap();
        let engine = EngineConfig::new(
            [3u8; crate::wire::SESSION_ID_LEN],
            client,
            daemon.public().noise_public,
        );
        let path = ClientPath::relay(Arc::new(RestartingRelay), "relay", None);
        let mut client = Client::connect(ClientConfig::new(engine, vec![path])).unwrap();
        let mut restarting = false;
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_secs(5), client.recv()).await
        {
            match event {
                ClientEvent::Status(status)
                    if status.detail.as_deref() == Some(RELAY_RESTARTING_DETAIL) =>
                {
                    restarting = true;
                }
                ClientEvent::Error { message, .. } => {
                    panic!("a relay restart is not an error: {message}")
                }
                ClientEvent::Closed { .. } => break,
                _ => {}
            }
        }
        assert!(restarting, "the status names the relay restart");
    }

    enum Delivery {
        Slow,
        DropFirst,
        Normal,
    }

    struct TestRelay(MockRelayLink, SessionId, Delivery);

    #[async_trait::async_trait]
    impl Link for TestRelay {
        fn is_relay(&self) -> bool {
            true
        }

        async fn send_packet(&mut self, packet: Vec<u8>) -> Result<(), LinkError> {
            if packet.len() >= crate::MAX_FRAGMENT_BYTES {
                match self.2 {
                    Delivery::Slow => tokio::time::sleep(Duration::from_secs(9)).await,
                    Delivery::DropFirst => {
                        self.2 = Delivery::Normal;
                        return Ok(());
                    }
                    Delivery::Normal => {}
                }
            }
            self.0
                .send(RelayFrame::Data {
                    session_id: self.1,
                    packet,
                })
                .await
                .map_err(|_| LinkError::Closed)
        }

        async fn recv_packet(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
            match self.0.recv().await {
                Ok(Some(RelayFrame::Data { packet, .. })) => Ok(Some(packet)),
                _ => Ok(None),
            }
        }
    }

    #[tokio::test(start_paused = true)]
    async fn native_relay_waits_for_a_slow_full_record_ahead_of_the_pong() {
        let service = Arc::new(SecureService::new(SecureOptions::new(
            DeviceIdentity::generate().unwrap(),
        )));
        let device = DeviceIdentity::generate().unwrap();
        service.allow(device.public().noise_public);
        let session_id = [9u8; crate::wire::SESSION_ID_LEN];
        let engine = EngineConfig::new(session_id, device, service.public_identity().noise_public);
        let relay = Arc::new(MockRelayConnector::default());
        let server = relay
            .relay()
            .connect(RelayRequest {
                endpoint: "relay".into(),
                session_id,
                role: RelayRole::Daemon,
                token: None,
            })
            .unwrap();
        let path = ClientPath::relay(relay, "relay", None);
        let mut client = Client::connect(ClientConfig::new(engine, vec![path])).unwrap();
        let outcome = service
            .accept(Box::new(TestRelay(server, session_id, Delivery::Slow)))
            .await
            .unwrap();
        let AcceptOutcome::New(handle) = outcome else {
            panic!("expected a new session");
        };
        let payload = AppFrame::binary(vec![7; crate::MAX_FRAGMENT_BYTES]);
        handle.send(payload.clone()).unwrap();
        let started = tokio::time::Instant::now();
        let received = tokio::time::timeout(Duration::from_secs(12), async {
            loop {
                match client.recv().await.unwrap() {
                    ClientEvent::Frame(frame) => break frame,
                    ClientEvent::Error { message, .. } => panic!("path failed: {message}"),
                    ClientEvent::Closed { reason } => panic!("closed: {reason}"),
                    _ => {}
                }
            }
        })
        .await
        .unwrap();
        assert!(started.elapsed() >= Duration::from_secs(9));
        assert_eq!(received, payload);
        client.close().await;
    }

    #[tokio::test(start_paused = true)]
    async fn native_driver_redials_and_replays_after_a_lost_relay_packet() {
        // Each dial gets its own pair. The first socket stays open even
        // after losing a packet, so only the driver's deadline can help.
        struct Dials(mpsc::UnboundedSender<MockRelayLink>);

        #[async_trait::async_trait]
        impl RelayConnector for Dials {
            async fn connect(
                &self,
                request: RelayRequest,
            ) -> Result<Box<dyn RelayLink>, RelayError> {
                let relay = MockRelayConnector::default();
                let server = relay.relay().connect(RelayRequest {
                    role: RelayRole::Daemon,
                    ..request.clone()
                })?;
                self.0.send(server).map_err(|_| RelayError::Closed)?;
                relay.connect(request).await
            }
        }

        let service = Arc::new(SecureService::new(SecureOptions::new(
            DeviceIdentity::generate().unwrap(),
        )));
        let device = DeviceIdentity::generate().unwrap();
        service.allow(device.public().noise_public);
        let session_id = [8u8; crate::wire::SESSION_ID_LEN];
        let engine = EngineConfig::new(session_id, device, service.public_identity().noise_public);
        let (tx, mut rx) = mpsc::unbounded_channel();
        let path = ClientPath::relay(Arc::new(Dials(tx)), "relay", None);
        let mut client = Client::connect(ClientConfig::new(engine, vec![path])).unwrap();
        let first = TestRelay(rx.recv().await.unwrap(), session_id, Delivery::DropFirst);
        let AcceptOutcome::New(handle) = service.accept(Box::new(first)).await.unwrap() else {
            panic!("expected a new session");
        };
        // Losing the sealed data record makes the following Ping fail.
        let payload = AppFrame::binary(vec![5; crate::MAX_FRAGMENT_BYTES]);
        handle.send(payload.clone()).unwrap();
        tokio::time::timeout(Duration::from_secs(2), async {
            let next = TestRelay(rx.recv().await.unwrap(), session_id, Delivery::Normal);
            assert!(matches!(
                service.accept(Box::new(next)).await.unwrap(),
                AcceptOutcome::Resumed { session_id: resumed } if resumed == session_id
            ));
            let mut saw_error = false;
            loop {
                match client.recv().await.unwrap() {
                    ClientEvent::Error { .. } => saw_error = true,
                    ClientEvent::Frame(frame) => {
                        assert!(saw_error);
                        assert_eq!(frame, payload);
                        break;
                    }
                    ClientEvent::Closed { reason } => panic!("closed: {reason}"),
                    _ => {}
                }
            }
        })
        .await
        .expect("recovery must not sleep until the resume grace expires");
        client.close().await;
    }

    #[test]
    fn config_starts_with_a_fast_tick() {
        let daemon = DeviceIdentity::generate().unwrap();
        let client = DeviceIdentity::generate().unwrap();
        let engine = EngineConfig::new(
            [1u8; crate::wire::SESSION_ID_LEN],
            client,
            daemon.public().noise_public,
        );
        let config = ClientConfig::new(engine, Vec::new());
        assert!(config.tick <= Duration::from_millis(50));
    }

    struct TungsteniteLink {
        ws: tokio_tungstenite::WebSocketStream<tokio::net::TcpStream>,
    }

    #[async_trait::async_trait]
    impl crate::server::Link for TungsteniteLink {
        async fn send_packet(&mut self, bytes: Vec<u8>) -> Result<(), crate::server::LinkError> {
            self.ws
                .send(Message::Binary(bytes.into()))
                .await
                .map_err(|error| crate::server::LinkError::Transport(error.to_string()))
        }

        async fn recv_packet(&mut self) -> Result<Option<Vec<u8>>, crate::server::LinkError> {
            loop {
                match self.ws.next().await {
                    Some(Ok(Message::Binary(bytes))) => return Ok(Some(bytes.to_vec())),
                    Some(Ok(Message::Close(_))) | None => return Ok(None),
                    Some(Ok(_)) => {}
                    Some(Err(error)) => {
                        return Err(crate::server::LinkError::Transport(error.to_string()));
                    }
                }
            }
        }
    }

    async fn run_upgrade_handshake_roundtrip(accept_upgrade_header: bool) {
        use crate::server::{AcceptOutcome, LinkOrigin, SecureOptions, SecureService};
        use tokio_tungstenite::tungstenite::handshake::server::{Request, Response};

        let daemon = DeviceIdentity::generate().unwrap();
        let client_id = DeviceIdentity::generate().unwrap();
        let service = Arc::new(SecureService::new(SecureOptions::new(daemon.clone())));
        service.allow(client_id.public().noise_public);

        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let addr = listener.local_addr().unwrap();
        let server_service = Arc::clone(&service);
        let seen_header = Arc::new(std::sync::atomic::AtomicBool::new(false));
        let seen_header_srv = Arc::clone(&seen_header);

        let server_task = tokio::spawn(async move {
            let (stream, _) = listener.accept().await.unwrap();
            let mut extracted: Option<Vec<u8>> = None;
            #[allow(clippy::result_large_err)]
            let ws =
                tokio_tungstenite::accept_hdr_async(stream, |req: &Request, mut resp: Response| {
                    if let Some(raw) = req
                        .headers()
                        .get(HANDSHAKE_UPGRADE_HEADER)
                        .and_then(|v| v.to_str().ok())
                        .and_then(|s| hex::decode(s).ok())
                    {
                        seen_header_srv.store(true, std::sync::atomic::Ordering::SeqCst);
                        if accept_upgrade_header {
                            extracted = Some(raw);
                            resp.headers_mut().insert(
                                HeaderName::from_static(HANDSHAKE_UPGRADE_HEADER),
                                HeaderValue::from_static("1"),
                            );
                        }
                    }
                    Ok(resp)
                })
                .await
                .unwrap();

            let outcome = server_service
                .accept_with_initial_packet(
                    Box::new(TungsteniteLink { ws }),
                    LinkOrigin::Loopback,
                    extracted,
                )
                .await
                .unwrap();
            let AcceptOutcome::New(mut handle) = outcome else {
                panic!("expected new session");
            };
            let frame = handle.recv().await.unwrap();
            assert_eq!(frame.payload, b"hello-upgrade");
            handle.send(AppFrame::text("ack-upgrade")).unwrap();
        });

        let engine = EngineConfig::new(
            [7u8; crate::wire::SESSION_ID_LEN],
            client_id,
            daemon.public().noise_public,
        );
        let path = ClientPath::websocket(TransportPathKind::Direct, format!("ws://{addr}/secure"));
        let mut client = Client::connect(ClientConfig::new(engine, vec![path])).unwrap();
        client.send(AppFrame::text("hello-upgrade")).await.unwrap();

        let mut got_reply = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while tokio::time::Instant::now() < deadline {
            match tokio::time::timeout(Duration::from_secs(2), client.recv()).await {
                Ok(Some(ClientEvent::Frame(frame))) => {
                    assert_eq!(frame.payload, b"ack-upgrade");
                    got_reply = true;
                    break;
                }
                Ok(Some(ClientEvent::Closed { reason })) => {
                    panic!("closed before reply: {reason}");
                }
                Ok(Some(_)) => {}
                other => panic!("unexpected client event: {other:?}"),
            }
        }
        assert!(got_reply, "received application reply");
        assert!(
            seen_header.load(std::sync::atomic::Ordering::SeqCst),
            "client sent x-rein-handshake header on /secure upgrade"
        );
        client.close().await;
        server_task.await.unwrap();
    }

    #[tokio::test]
    async fn websocket_upgrade_handshake_header_establishes_without_extra_msg1_frame() {
        run_upgrade_handshake_roundtrip(true).await;
    }

    #[tokio::test]
    async fn websocket_upgrade_falls_back_when_peer_ignores_handshake_header() {
        run_upgrade_handshake_roundtrip(false).await;
    }
}
