//! Cross-machine MCP sharing, the target-machine half (ADR-037).
//!
//! The owner (machine A) already stores shares, enforces policy and serves
//! `/secure-mcp`. This module is everything machine B needs to *use* a share:
//!
//! 1. [`PeerDirectory`] — the sibling daemons B may talk to: their pinned
//!    Noise key and the endpoints to reach them. Production fills it from
//!    rein-connect (`remote::peers`); embedders and tests can add peers
//!    directly with [`PeerDirectory::replace_source`].
//! 2. Grant discovery — B dials each online peer's `/secure-mcp` with a
//!    `grants` handshake. The peer authenticates B by its daemon key, derives
//!    B's machine from that key (never from anything B says) and **pushes** the
//!    full grant set: once on connect and again whenever a share is added,
//!    changed or removed, or B stops being a peer. Nothing polls.
//! 3. Registration — for every granted server B builds a
//!    [`TransportMcpTunnel`] to the owner and calls
//!    [`McpHub::register_remote`], so B's harnesses see the tools. A dropped
//!    grant, a dropped connection or a removed peer unregisters them again.
//!
//! Wire shape on the owner's `/secure-mcp` route, after the Noise handshake:
//!
//! ```text
//! B -> A   {LEGACY_MCP_GRANTS_KEY: LEGACY_MCP_GRANTS_HANDSHAKE}
//! A -> B   {"grants": [{"server": "github", "policy": {..}}]}      (a full snapshot, repeated on every change)
//! ```

use std::collections::{BTreeMap, HashMap};
use std::net::IpAddr;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, RwLock};
use std::time::{Duration, Instant};

use rein_mcp::hub::McpHub;
use rein_mcp::sharing::McpTunnel;
use rein_protocol::{HostId, McpSharePolicy, TransportPathKind};
use rein_transport::AppFrame;
use rein_transport::client::{Client, ClientConfig, ClientEvent, ClientPath};
use rein_transport::engine::EngineConfig;
use rein_transport::keys::{DeviceIdentity, KEY_LEN};
use rein_transport::server::SecureService;
use rein_transport::wire::SESSION_ID_LEN;
use serde::{Deserialize, Serialize};
use serde_json::json;
use tokio::sync::{Mutex, watch};
use tokio::task::JoinHandle;

use crate::mcp::{TransportMcpTunnel, TunnelConnection};
use crate::remote::{DeviceRegistry, PeerRelayConnector, RelayDialer, Role, SessionIdentity};

/// Marker for the grant-discovery handshake on `/secure-mcp`.
pub(crate) const GRANTS_HANDSHAKE: &str = rein_protocol::legacy::LEGACY_MCP_GRANTS_HANDSHAKE;

/// How long B waits for the owner while establishing a grants session.
const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);

/// First and last retry delay after a grants session drops.
const MIN_BACKOFF: Duration = Duration::from_millis(500);
const MAX_BACKOFF: Duration = Duration::from_secs(30);

/// One sibling daemon this machine may exchange MCP shares with.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Peer {
    /// The peer's host id, which is what a `Share { to_machine }` names.
    pub host: HostId,
    /// Display name.
    pub name: String,
    /// The peer daemon's pinned X25519 static key.
    pub noise_public: [u8; KEY_LEN],
    /// `ip:port` candidates for the peer's listener, preferred first. LAN and
    /// tailnet addresses; the relay is carried separately because it is opened
    /// as an authenticated session on this daemon's existing relay socket.
    pub endpoints: Vec<String>,
    /// The peer's rein-connect machine id, needed to open a relay session.
    pub machine_id: Option<String>,
    /// Advertised relay base URL (`relay:<url>` without the prefix), when the
    /// peer published one.
    pub relay: Option<String>,
    /// The peer daemon's connect device id. This is the value
    /// `McpSharePolicy::allowed_devices` compares; it is registered as the
    /// `Host` entry's device id.
    pub device_id: Option<String>,
    /// Whether the peer is believed reachable. An offline peer is not dialled.
    pub online: bool,
}

/// The sibling daemons of this account, by source.
///
/// The directory owns the peer daemons' entries in the device registry and
/// the secure-transport allowlist. A peer that appears is registered as a
/// `Host` (provenance connect, no client scopes) and allowed to complete a
/// handshake; a peer that disappears (machine or device revoked) is removed
/// from the registry, revoked and its live sessions are closed. A registered
/// host is only ever accepted on `/secure-mcp`.
pub struct PeerDirectory {
    sources: RwLock<BTreeMap<String, Vec<Peer>>>,
    secure: RwLock<Option<Arc<SecureService>>>,
    devices: RwLock<Option<Arc<DeviceRegistry>>>,
    version: watch::Sender<u64>,
    /// Consecutive registry-write failures per peer key, and when the next
    /// attempt may retry. A failed admission is never permanent for the run.
    retries: std::sync::Mutex<HashMap<[u8; KEY_LEN], RetryState>>,
    /// The session that supplied the connect source. Updated under the
    /// registry owner lock, which also covers the admission retry driver.
    connect_owner: std::sync::Mutex<Option<SessionIdentity>>,
    /// Wakes the retry driver when a source reports (or devices attach) so it
    /// can recompute its earliest deadline or re-run `apply`.
    retry_notify: tokio::sync::Notify,
    /// Whether a source has reported the authoritative peer set at least once.
    /// Until then an empty directory is "not loaded yet", not "no peers".
    reconciled: AtomicBool,
}

/// Bounded backoff for a peer admission whose registry write keeps failing.
struct RetryState {
    failures: u32,
    next_attempt: Instant,
}

impl RetryState {
    /// The delay before the next attempt. The first retry is immediate so a
    /// transient failure heals on the next report; later ones back off
    /// exponentially up to 30 seconds.
    fn delay(failures: u32) -> Duration {
        if failures <= 1 {
            return Duration::ZERO;
        }
        let factor = 1u64 << (failures.saturating_sub(1)).min(7);
        Duration::from_millis((250 * factor).min(30_000))
    }
}

impl Default for PeerDirectory {
    fn default() -> Self {
        Self::new()
    }
}

impl PeerDirectory {
    /// An empty directory.
    pub fn new() -> Self {
        Self {
            sources: RwLock::new(BTreeMap::new()),
            secure: RwLock::new(None),
            devices: RwLock::new(None),
            version: watch::channel(0).0,
            retries: std::sync::Mutex::new(HashMap::new()),
            connect_owner: std::sync::Mutex::new(None),
            retry_notify: tokio::sync::Notify::new(),
            reconciled: AtomicBool::new(false),
        }
    }

    /// Points the directory at the transport whose allowlist it maintains.
    pub fn attach_secure(&self, service: Arc<SecureService>) {
        *self
            .secure
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(service);
    }

    /// Points the directory at the registry that records peer daemons as hosts
    /// (and registers the peers it already knows).
    pub fn attach_devices(&self, devices: Arc<DeviceRegistry>) {
        *self
            .devices
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(devices);
        self.apply(&[], &self.peers());
        self.retry_notify.notify_one();
    }

    /// Replaces every peer a named source reported. Sources are independent
    /// (`connect`, `static`, ...); the directory serves their union.
    pub fn replace_source(&self, source: &str, peers: Vec<Peer>) {
        let before = self.peers();
        {
            let mut sources = self
                .sources
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            if peers.is_empty() {
                sources.remove(source);
            } else {
                sources.insert(source.to_owned(), peers);
            }
        }
        let after = self.peers();
        // A source has now reported: its union is authoritative even when
        // empty, so persisted hosts absent from it are revoked on this pass.
        self.reconciled.store(true, Ordering::SeqCst);
        // Even an unchanged report runs `apply`: a peer whose registry write
        // failed while it stayed in the set must be retried, not skipped
        // because the in-memory diff is empty.
        self.apply(&before, &after);
        self.retry_notify.notify_one();
        self.version.send_modify(|version| *version += 1);
    }

    /// Commit the entire report under the same lock as sign-out. The read
    /// itself can take seconds and always happens before taking this lock.
    pub(crate) fn replace_connect(
        &self,
        devices: &DeviceRegistry,
        owner: &SessionIdentity,
        report: impl FnOnce() -> Vec<Peer>,
    ) -> bool {
        devices
            .as_owner(owner, || {
                *self.connect_owner.lock().unwrap_or_else(|p| p.into_inner()) = Some(owner.clone());
                self.replace_source("connect", report());
            })
            .is_some()
    }

    /// Called with the registry owner locked. Clear a former account before
    /// another discovery read or retry, even if the new account is offline.
    pub(crate) fn discard_stale_connect(&self, current: Option<&SessionIdentity>) {
        let mut listed = self.connect_owner.lock().unwrap_or_else(|p| p.into_inner());
        if listed.is_some() && listed.as_ref() != current {
            *listed = None;
            drop(listed);
            self.replace_source("connect", Vec::new());
        }
    }

    /// Retry the current set. A cached copy from before a sign-out or a
    /// replacement could otherwise put a revoked host back on the allowlist.
    pub fn retry_pending(&self) {
        let devices = self
            .devices
            .read()
            .unwrap_or_else(|p| p.into_inner())
            .clone();
        if let Some(devices) = devices {
            devices.with_connect_owner(|current| {
                self.discard_stale_connect(current);
                let peers = self.peers();
                self.apply(&peers, &peers);
            });
        }
    }

    /// The earliest backoff deadline among pending admissions, if any.
    fn next_retry(&self) -> Option<Instant> {
        self.retries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .map(|retry| retry.next_attempt)
            .min()
    }

    /// Drives pending admissions on their own backoff timers.
    ///
    /// A failed `register_host` used to wait for another peer report, which may
    /// never arrive while the peer set is stable. This task wakes on a report
    /// and, whenever a retry is pending, on its earliest deadline; it stops
    /// arming the timer when nothing is pending.
    pub async fn run_retries(self: Arc<Self>) {
        loop {
            if let Some(deadline) = self.next_retry() {
                tokio::select! {
                    _ = self.retry_notify.notified() => {}
                    _ = tokio::time::sleep_until(tokio::time::Instant::from_std(deadline)) => {
                        self.retry_pending();
                    }
                }
            } else {
                self.retry_notify.notified().await;
            }
        }
    }

    /// Mirrors a change of the peer set into the device registry and the
    /// transport allowlist.
    fn apply(&self, before: &[Peer], after: &[Peer]) {
        let devices = self
            .devices
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let service = self
            .secure
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        // Reconcile the *persisted* peer entries too, not just the previous
        // in-memory set. After a restart the directory starts empty, so the
        // before/after diff would otherwise keep a revoked peer's key allowed
        // forever. Only a source report makes this authoritative: until then
        // the directory is still loading.
        if self.reconciled.load(Ordering::SeqCst)
            && let Some(devices) = &devices
        {
            for key in devices.connect_host_keys() {
                if after.iter().any(|peer| peer.noise_public == key) {
                    continue;
                }
                let (removed, persisted) = devices.remove_key(&key);
                if removed {
                    if let Some(service) = &service {
                        service.unpair(key);
                    }
                    tracing::info!(
                        key = %hex::encode(key),
                        "revoked a peer daemon missing from the connect peer set"
                    );
                }
                if let Err(error) = persisted {
                    tracing::warn!(
                        key = %hex::encode(key),
                        %error,
                        "the peer revocation could not be persisted"
                    );
                }
            }
        }
        let now = Instant::now();
        let mut retries = self
            .retries
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        for peer in after {
            if let Some(devices) = &devices {
                // A key that already holds client scopes is never silently
                // re-roled into a peer daemon. A persisted entry still waiting
                // for its own source counts too: the role is the dangerous part.
                if devices.registered_role(&peer.noise_public) == Some(Role::Client) {
                    tracing::warn!(
                        peer = %peer.host,
                        "a peer daemon key is already a paired client; not registering it as a host"
                    );
                    // Drop any pending retry so the driver cannot spin on a
                    // peer it will never admit.
                    retries.remove(&peer.noise_public);
                    continue;
                }
            }
            // Skip only when the registry already records *this* host and the
            // transport admitted it. An identical source report after a failed
            // write is exactly the case that must try again.
            let registered = devices.as_ref().is_some_and(|devices| {
                devices
                    .authorization(&peer.noise_public)
                    .is_some_and(|auth| {
                        auth.role == Role::Host
                            && auth.machine.as_ref() == Some(&peer.host)
                            && auth.device_id == peer.device_id
                    })
            });
            let admitted = service
                .as_ref()
                .is_none_or(|service| service.is_allowed(&peer.noise_public));
            if registered && admitted {
                retries.remove(&peer.noise_public);
                continue;
            }
            if retries
                .get(&peer.noise_public)
                .is_some_and(|retry| now < retry.next_attempt)
            {
                continue;
            }
            if let Some(devices) = &devices
                && let Err(error) = devices.register_host(
                    peer.host.clone(),
                    peer.noise_public,
                    peer.device_id.clone(),
                )
            {
                tracing::warn!(peer = %peer.host, %error, "could not register a peer daemon");
                let retry = retries.entry(peer.noise_public).or_insert(RetryState {
                    failures: 0,
                    next_attempt: now,
                });
                retry.failures = retry.failures.saturating_add(1);
                retry.next_attempt = now + RetryState::delay(retry.failures);
                continue;
            }
            retries.remove(&peer.noise_public);
            if let Some(service) = &service {
                service.allow(peer.noise_public);
            }
        }
        for old in before {
            if after
                .iter()
                .any(|peer| peer.noise_public == old.noise_public)
            {
                continue;
            }
            if let Some(devices) = &devices
                && devices.registered_role(&old.noise_public) == Some(Role::Host)
            {
                let (removed, persisted) = devices.remove_key(&old.noise_public);
                if let Err(error) = persisted
                    && removed
                {
                    tracing::warn!(peer = %old.host, %error, "a peer revocation could not be saved");
                }
            }
            if let Some(service) = &service {
                service.unpair(old.noise_public);
            }
            retries.remove(&old.noise_public);
        }
    }

    /// Every known peer, sorted by host id; the first source wins a host id.
    pub fn peers(&self) -> Vec<Peer> {
        let sources = self
            .sources
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut merged: BTreeMap<HostId, Peer> = BTreeMap::new();
        for peer in sources.values().flatten() {
            merged
                .entry(peer.host.clone())
                .or_insert_with(|| peer.clone());
        }
        merged.into_values().collect()
    }

    /// A receiver that changes whenever the peer set does.
    pub fn subscribe(&self) -> watch::Receiver<u64> {
        self.version.subscribe()
    }
}

/// One grant on the wire.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub(crate) struct WireGrant {
    server: String,
    #[serde(default)]
    policy: McpSharePolicy,
    /// The owner's upstream revision for the server (ADR-149): an opaque id
    /// it persists, new when it gives the server another endpoint or value
    /// or shares another server under the name. Apps shown here are bound
    /// to it and send it back with each request, and the owner refuses one
    /// whose revision it no longer runs. Empty from an older owner.
    #[serde(default, skip_serializing_if = "String::is_empty")]
    revision: String,
}

/// Owner side: serves one grants session until the peer goes away, is revoked
/// or the connection drops.
///
/// `machine` is the verified identity of the caller, resolved by the device
/// registry from its Noise key before this runs. `still_peer` re-checks that
/// identity on every change so a revoked or re-roled key stops receiving.
pub(crate) async fn serve_grants(
    hub: Arc<McpHub>,
    peers: Arc<PeerDirectory>,
    machine: HostId,
    still_peer: impl Fn() -> bool,
    sender: rein_transport::server::SessionSender,
    mut frames: tokio::sync::mpsc::Receiver<AppFrame>,
) {
    let mut grants_rx = hub.subscribe_grants();
    let mut peers_rx = peers.subscribe();
    let mut last: Option<Vec<WireGrant>> = None;
    loop {
        // Mark both channels seen *before* reading state so a change that
        // lands while we send is never lost.
        grants_rx.borrow_and_update();
        peers_rx.borrow_and_update();
        if !still_peer() {
            tracing::info!(%machine, "closing a grants session: the peer was removed");
            sender.close();
            return;
        }
        let snapshot = match hub.grants_for(&machine).await {
            Ok(grants) => grants
                .into_iter()
                .map(|(server, policy, revision)| WireGrant {
                    server,
                    policy,
                    revision,
                })
                .collect::<Vec<_>>(),
            Err(error) => {
                tracing::warn!(%error, "could not read the share grants");
                return;
            }
        };
        if last.as_ref() != Some(&snapshot) {
            let frame = json!({ "grants": snapshot });
            if sender.send(AppFrame::text(frame.to_string())).is_err() {
                return;
            }
            last = Some(snapshot);
        }
        tokio::select! {
            changed = grants_rx.changed() => if changed.is_err() { return },
            changed = peers_rx.changed() => if changed.is_err() { return },
            frame = frames.recv() => if frame.is_none() { return },
        }
    }
}

/// Whether `addr` is in the CGNAT range Tailscale hands out.
fn is_tailnet(addr: &str) -> bool {
    let host = addr.rsplit_once(':').map_or(addr, |(host, _)| host);
    matches!(host.parse::<IpAddr>(), Ok(IpAddr::V4(ip))
        if ip.octets()[0] == 100 && (64..128).contains(&ip.octets()[1]))
}

/// The `ws://` URLs for a peer's endpoint candidates.
pub(crate) fn endpoint_urls(peer: &Peer) -> Vec<String> {
    peer.endpoints
        .iter()
        .filter(|endpoint| !endpoint.starts_with("relay:"))
        .map(|endpoint| format!("ws://{endpoint}/secure-mcp"))
        .collect()
}

/// Every candidate path to a peer, most preferred first.
///
/// Direct and tailnet sockets are probed in parallel by the engine, which
/// ranks the relay last. The relay path is only built when both the peer's
/// connect machine id and this daemon's shared relay socket are known.
pub(crate) fn peer_paths(peer: &Peer, relay: Option<&Arc<RelayDialer>>) -> Vec<ClientPath> {
    let mut paths: Vec<ClientPath> = endpoint_urls(peer)
        .into_iter()
        .map(|url| {
            let host = url
                .trim_start_matches("ws://")
                .split('/')
                .next()
                .unwrap_or_default();
            let kind = if is_tailnet(host) {
                TransportPathKind::Tailscale
            } else {
                TransportPathKind::Direct
            };
            ClientPath::websocket(kind, url)
        })
        .collect();
    if let (Some(dialer), Some(machine)) = (relay, peer.machine_id.as_deref()) {
        let connector = Arc::new(PeerRelayConnector::new(Arc::clone(dialer), machine));
        paths.push(ClientPath::relay(
            connector,
            peer.relay.clone().unwrap_or_else(|| "relay".into()),
            None,
        ));
    }
    paths
}

/// Opens an authenticated secure session to a peer's `/secure-mcp`, probing
/// every candidate endpoint through the multipath engine.
pub(crate) async fn establish(
    paths: Vec<ClientPath>,
    identity: &DeviceIdentity,
    daemon_public: [u8; KEY_LEN],
) -> Result<Client, String> {
    if paths.is_empty() {
        return Err("the peer has no reachable endpoint".into());
    }
    let session_id: [u8; SESSION_ID_LEN] = rand::random();
    let timeout = if paths
        .iter()
        .any(|path| path.kind == TransportPathKind::Relay)
    {
        Duration::from_secs(20)
    } else {
        CONNECT_TIMEOUT
    };
    let engine = EngineConfig::new(session_id, identity.clone(), daemon_public);
    let mut client =
        Client::connect(ClientConfig::new(engine, paths)).map_err(|error| error.to_string())?;
    let events = futures::stream::unfold(&mut client, |client| async move {
        client.recv().await.map(|event| (event, client))
    });
    wait_for_handshake(timeout, events).await?;
    Ok(client)
}

async fn wait_for_handshake(
    timeout: Duration,
    events: impl futures::Stream<Item = ClientEvent>,
) -> Result<(), String> {
    use futures::StreamExt as _;
    let mut events = std::pin::pin!(events);
    let deadline = tokio::time::Instant::now() + timeout;
    while tokio::time::Instant::now() < deadline {
        match tokio::time::timeout_at(deadline, events.next()).await {
            Ok(Some(ClientEvent::Established(_))) => return Ok(()),
            Ok(Some(ClientEvent::Closed { reason })) => {
                return Err(format!("the secure MCP tunnel closed: {reason}"));
            }
            Ok(Some(_)) => {}
            Ok(None) => return Err("the secure MCP client stopped during connect".into()),
            Err(_) => break,
        }
    }
    Err("timed out opening the secure MCP tunnel".into())
}

/// A tunnel that always opens `remote`, whatever local alias it is registered
/// under (an alias differs when the owner's server name is already taken here).
struct AliasTunnel {
    inner: TransportMcpTunnel,
    remote: String,
}

#[async_trait::async_trait]
impl McpTunnel for AliasTunnel {
    async fn open(
        &self,
        _server: &str,
    ) -> Result<Arc<dyn rein_mcp::sharing::TunnelSession>, rein_mcp::upstream::UpstreamError> {
        self.inner.open(&self.remote).await
    }
}

/// Everything one machine B needs to follow its peers' grants.
pub(crate) struct PeerLinks {
    hub: Arc<McpHub>,
    peers: Arc<PeerDirectory>,
    identity: DeviceIdentity,
    local_host: HostId,
    /// The daemon's shared relay socket, when rein-connect is configured.
    /// Peer sessions are multiplexed over it as a fallback path.
    relay: Option<Arc<RelayDialer>>,
}

/// A running per-peer task.
struct PeerTask {
    peer: Peer,
    stop: watch::Sender<bool>,
    handle: JoinHandle<()>,
}

impl PeerLinks {
    pub(crate) fn new(
        hub: Arc<McpHub>,
        peers: Arc<PeerDirectory>,
        identity: DeviceIdentity,
        local_host: HostId,
        relay: Option<Arc<RelayDialer>>,
    ) -> Self {
        Self {
            hub,
            peers,
            identity,
            local_host,
            relay,
        }
    }

    /// Keeps one grants task per online peer until `stop` fires. A changed or
    /// removed peer stops its task, which unregisters everything it had
    /// registered.
    pub(crate) async fn run(self, mut stop: watch::Receiver<bool>) {
        let mut peers_rx = self.peers.subscribe();
        let mut tasks: HashMap<HostId, PeerTask> = HashMap::new();
        loop {
            peers_rx.borrow_and_update();
            let wanted: Vec<Peer> = self
                .peers
                .peers()
                .into_iter()
                .filter(|peer| peer.online && peer.host != self.local_host)
                .collect();
            let stale: Vec<HostId> = tasks
                .iter()
                .filter(|(host, task)| {
                    wanted
                        .iter()
                        .find(|peer| &peer.host == *host)
                        .is_none_or(|peer| peer != &task.peer)
                })
                .map(|(host, _)| host.clone())
                .collect();
            for host in stale {
                if let Some(task) = tasks.remove(&host) {
                    let _ = task.stop.send(true);
                    let _ = task.handle.await;
                }
            }
            for peer in wanted {
                if tasks.contains_key(&peer.host) {
                    continue;
                }
                let (stop_tx, stop_rx) = watch::channel(false);
                let handle = tokio::spawn(run_peer(
                    peer.clone(),
                    Arc::clone(&self.hub),
                    self.identity.clone(),
                    self.local_host.clone(),
                    self.relay.clone(),
                    stop_rx,
                ));
                tasks.insert(
                    peer.host.clone(),
                    PeerTask {
                        peer,
                        stop: stop_tx,
                        handle,
                    },
                );
            }
            tokio::select! {
                changed = peers_rx.changed() => if changed.is_err() { break },
                _ = stop.changed() => break,
            }
        }
        for (_, task) in tasks.drain() {
            let _ = task.stop.send(true);
            let _ = task.handle.await;
        }
    }
}

struct GrantRetries(Duration);

impl GrantRetries {
    fn next_delay(&mut self, jitter: f64) -> Duration {
        let delay = self.0.mul_f64(0.5 + jitter * 0.5);
        self.0 = (self.0 * 2).min(MAX_BACKOFF);
        delay
    }

    // A valid snapshot (even an empty one) proves the session worked.
    // Establishing a socket alone does not.
    fn snapshot(&mut self, text: &str) -> Option<Vec<WireGrant>> {
        #[derive(Deserialize)]
        struct Snapshot {
            grants: Vec<WireGrant>,
        }
        let snapshot: Snapshot = serde_json::from_str(text).ok()?;
        self.0 = MIN_BACKOFF;
        Some(snapshot.grants)
    }
}

/// Follows one peer: connect, mirror its grants, clean up, back off, repeat.
async fn run_peer(
    peer: Peer,
    hub: Arc<McpHub>,
    identity: DeviceIdentity,
    local_host: HostId,
    relay: Option<Arc<RelayDialer>>,
    mut stop: watch::Receiver<bool>,
) {
    let registered: Arc<Mutex<HashMap<String, String>>> = Arc::new(Mutex::new(HashMap::new()));
    let mut retries = GrantRetries(MIN_BACKOFF);
    loop {
        let outcome = tokio::select! {
            outcome = follow(&peer, &hub, &identity, &local_host, &registered, relay.as_ref(), &mut retries) => outcome,
            _ = stop.changed() => Err(String::new()),
        };
        // A closed session or a stop both drop everything the peer granted;
        // a reconnect starts from the peer's fresh snapshot.
        for (_, alias) in registered.lock().await.drain() {
            hub.unregister_remote(&alias).await;
        }
        if *stop.borrow() {
            return;
        }
        if let Err(error) = outcome {
            tracing::debug!(peer = %peer.host, %error, "grants session ended");
        }
        tokio::select! {
            _ = tokio::time::sleep(retries.next_delay(rand::random())) => {}
            _ = stop.changed() => return,
        }
    }
}

async fn follow(
    peer: &Peer,
    hub: &Arc<McpHub>,
    identity: &DeviceIdentity,
    local_host: &HostId,
    registered: &Arc<Mutex<HashMap<String, String>>>,
    relay: Option<&Arc<RelayDialer>>,
    retries: &mut GrantRetries,
) -> Result<(), String> {
    let paths = peer_paths(peer, relay);
    let mut client = establish(paths.clone(), identity, peer.noise_public).await?;
    client
        .send(AppFrame::text(
            json!({ rein_protocol::legacy::LEGACY_MCP_GRANTS_KEY: GRANTS_HANDSHAKE }).to_string(),
        ))
        .await
        .map_err(|error| error.to_string())?;
    loop {
        match client.recv().await {
            Some(ClientEvent::Frame(frame)) => {
                let Some(text) = frame.as_text() else {
                    continue;
                };
                let Some(grants) = retries.snapshot(text) else {
                    continue;
                };
                reconcile(peer, hub, identity, local_host, registered, &paths, &grants).await;
            }
            Some(ClientEvent::Closed { reason }) => return Err(reason.to_string()),
            Some(_) => {}
            None => return Err("the grants session stopped".into()),
        }
    }
}

/// Makes the hub's remote bindings for `peer` match `grants` exactly.
async fn reconcile(
    peer: &Peer,
    hub: &Arc<McpHub>,
    identity: &DeviceIdentity,
    local_host: &HostId,
    registered: &Arc<Mutex<HashMap<String, String>>>,
    paths: &[ClientPath],
    grants: &[WireGrant],
) {
    let mut registered = registered.lock().await;
    let wanted: Vec<&str> = grants.iter().map(|grant| grant.server.as_str()).collect();
    let gone: Vec<String> = registered
        .keys()
        .filter(|server| !wanted.contains(&server.as_str()))
        .cloned()
        .collect();
    for server in gone {
        if let Some(alias) = registered.remove(&server) {
            // Only this peer's binding goes: never a server configured here
            // that took the name, nor another computer's share.
            if hub.remote_owner(&alias) == Some((peer.host.clone(), server.clone())) {
                hub.unregister_remote(&alias).await;
            }
            tracing::info!(peer = %peer.host, %server, "a shared MCP server was withdrawn");
        }
    }
    for grant in grants {
        let existing = registered.get(&grant.server).cloned();
        // A server configured here may have taken the alias since it was
        // bound (ADR-149): the share then moves to a free one, and the
        // server here keeps its name, its upstream and its identity.
        let ours = match &existing {
            Some(alias) => {
                !hub.has_local_server(alias).await
                    && hub.remote_owner(alias) == Some((peer.host.clone(), grant.server.clone()))
            }
            None => false,
        };
        if let Some(alias) = &existing {
            // The same upstream still, under an alias it still owns: nothing
            // to do. Another one under the same name (the owner replaced
            // it) is bound again below, so the apps the old one showed stop.
            let same = grant.revision.is_empty()
                || hub.remote_revision(alias).as_deref() == Some(grant.revision.as_str());
            if same && ours {
                continue;
            }
            if !ours {
                // Drops only this peer's binding; a server here keeps
                // running, and another computer's share stays.
                if hub.remote_owner(alias) == Some((peer.host.clone(), grant.server.clone())) {
                    hub.unregister_remote(alias).await;
                }
                registered.remove(&grant.server);
            }
        }
        let alias = match existing {
            Some(alias) if ours => alias,
            _ => free_alias(hub, peer, &grant.server).await,
        };
        let tunnel = AliasTunnel {
            inner: TransportMcpTunnel::new(TunnelConnection {
                paths: paths.to_vec(),
                identity: identity.clone(),
                daemon_public: peer.noise_public,
                machine: local_host.clone(),
                device_id: None,
            }),
            remote: grant.server.clone(),
        };
        let bound = hub
            .register_shared(
                alias.clone(),
                peer.host.clone(),
                grant.server.clone(),
                Some(grant.revision.clone()),
                Arc::new(tunnel),
            )
            .await;
        if !bound {
            // A server here took the name between the check and the bind;
            // the next snapshot binds the share under another alias.
            continue;
        }
        tracing::info!(peer = %peer.host, server = %grant.server, %alias, "registered a shared MCP server");
        registered.insert(grant.server.clone(), alias);
    }
}

/// A name for `peer`'s server `server` that nothing here holds: the name
/// itself, then the name with the peer's host, then numbered.
async fn free_alias(hub: &McpHub, peer: &Peer, server: &str) -> String {
    let host = peer
        .host
        .as_str()
        .trim_start_matches("host_")
        .replace('_', "-");
    let base = format!("{server}-{host}");
    let candidates = std::iter::once(server.to_owned())
        .chain(std::iter::once(base.clone()))
        .chain((2..).map(|index| format!("{base}-{index}")));
    for candidate in candidates.take(64) {
        if !hub.has_local_server(&candidate).await && !hub.is_remote(&candidate) {
            return candidate;
        }
    }
    format!("{base}-{}", uuid::Uuid::now_v7().simple())
}

#[cfg(test)]
mod tests {
    use super::*;

    async fn memory_hub() -> Arc<McpHub> {
        Arc::new(
            McpHub::open(
                HostId::new("host_b"),
                Arc::new(rein_mcp::registry::MemoryRegistry::new()),
                Arc::new(rein_mcp::secrets::MemorySecretStore::new()),
                rein_mcp::upstream::UpstreamLimits::default(),
            )
            .await
            .unwrap(),
        )
    }

    #[tokio::test(start_paused = true)]
    async fn incidental_events_never_renew_the_handshake_budget() {
        let start = tokio::time::Instant::now();
        let events = futures::stream::unfold(0, |step| async move {
            tokio::time::sleep(Duration::from_secs(3)).await;
            (step < 6).then(|| {
                (
                    ClientEvent::Error {
                        path: None,
                        message: "still dialing".into(),
                    },
                    step + 1,
                )
            })
        });
        let error = wait_for_handshake(CONNECT_TIMEOUT, events)
            .await
            .unwrap_err();
        assert!(error.contains("timed out"));
        assert_eq!(start.elapsed(), CONNECT_TIMEOUT);
    }

    #[test]
    fn only_a_valid_grants_snapshot_resets_the_jittered_retry() {
        let mut retries = GrantRetries(MIN_BACKOFF);
        for _ in 0..12 {
            retries.next_delay(1.0);
        }
        assert!(retries.snapshot(r#"{"grants":[{}]}"#).is_none());
        assert_eq!(retries.next_delay(1.0), MAX_BACKOFF);
        assert_eq!(retries.next_delay(0.0), MAX_BACKOFF / 2);
        assert!(retries.snapshot(r#"{"grants":[]}"#).unwrap().is_empty());
        assert_eq!(retries.next_delay(0.5), MIN_BACKOFF.mul_f64(0.75));
    }

    fn grant(server: &str, revision: &str) -> WireGrant {
        WireGrant {
            server: server.into(),
            policy: McpSharePolicy::default(),
            revision: revision.into(),
        }
    }

    /// Runs [`reconcile`] for one owner against `hub`.
    struct Follower {
        hub: Arc<McpHub>,
        owner: Peer,
        identity: DeviceIdentity,
        registered: Arc<Mutex<HashMap<String, String>>>,
    }

    impl Follower {
        fn new(hub: &Arc<McpHub>) -> Self {
            Self {
                hub: Arc::clone(hub),
                owner: peer("host_a", 9),
                identity: DeviceIdentity::generate().unwrap(),
                registered: Arc::new(Mutex::new(HashMap::new())),
            }
        }

        async fn sync(&self, grants: Vec<WireGrant>) {
            reconcile(
                &self.owner,
                &self.hub,
                &self.identity,
                &HostId::new("host_b"),
                &self.registered,
                &[],
                &grants,
            )
            .await;
        }

        async fn alias(&self, server: &str) -> Option<String> {
            self.registered.lock().await.get(server).cloned()
        }
    }

    #[tokio::test]
    async fn an_owner_replacing_a_shared_server_rebinds_it_so_old_apps_stop() {
        // ADR-149: the owner's revision crosses the peer link, and a new one
        // under the same name binds the server again under its alias.
        let hub = memory_hub().await;
        let follower = Follower::new(&hub);
        follower.sync(vec![grant("charts", "r1")]).await;
        let first = hub.server_identity("charts").await.unwrap();
        assert_eq!(first, "remote:host_a/charts#r1");
        assert_eq!(hub.upstream_revision("charts").await.as_deref(), Some("r1"));
        // The same snapshot again (a policy change, a reconnect) keeps it.
        follower.sync(vec![grant("charts", "r1")]).await;
        assert_eq!(hub.server_identity("charts").await.unwrap(), first);
        // Another server under the same name is another identity.
        follower.sync(vec![grant("charts", "r2")]).await;
        let second = hub.server_identity("charts").await.unwrap();
        assert_eq!(second, "remote:host_a/charts#r2");
        assert_eq!(hub.upstream_revision("charts").await.as_deref(), Some("r2"));
        assert_eq!(follower.alias("charts").await.as_deref(), Some("charts"));

        // An older owner sends none: the binding keeps a revision of its own.
        let old = serde_json::from_value::<WireGrant>(json!({"server": "charts"})).unwrap();
        assert!(old.revision.is_empty());
        follower.sync(vec![old]).await;
        assert_eq!(hub.server_identity("charts").await.unwrap(), second);
        assert!(
            !serde_json::to_string(&grant("x", ""))
                .unwrap()
                .contains("revision"),
            "an older peer never sees the field empty"
        );
    }

    struct Offline;

    #[async_trait::async_trait]
    impl McpTunnel for Offline {
        async fn open(
            &self,
            _server: &str,
        ) -> Result<Arc<dyn rein_mcp::sharing::TunnelSession>, rein_mcp::upstream::UpstreamError>
        {
            Err(rein_mcp::upstream::UpstreamError::Unavailable(
                "offline".into(),
            ))
        }
    }

    fn local_charts() -> rein_protocol::McpServerInput {
        rein_protocol::McpServerInput {
            name: "charts".into(),
            transport: rein_protocol::McpTransportInput::Http {
                url: "http://127.0.0.1:9/mcp".into(),
                headers: Vec::new(),
            },
            tags: Vec::new(),
            enabled: rein_protocol::McpEnabledMatrix::default(),
        }
    }

    async fn local_config(hub: &McpHub) -> Option<String> {
        hub.upstreams()
            .config("charts")
            .await
            .map(|config| config.kind().to_owned())
    }

    #[tokio::test]
    async fn a_server_added_here_keeps_its_name_when_a_share_is_bound_again() {
        // GPT review round 3: a peer shares `charts`, a server is then added
        // here as `charts`, and the peer changes its endpoint. Binding the
        // share again never overwrites the server here: it moves to a free
        // alias, and replacing or withdrawing it leaves the server here, its
        // upstream and its identity alone.
        let hub = memory_hub().await;
        let follower = Follower::new(&hub);
        follower.sync(vec![grant("charts", "r1")]).await;
        assert_eq!(follower.alias("charts").await.as_deref(), Some("charts"));

        hub.upsert(local_charts()).await.unwrap();
        let local = hub.server_identity("charts").await.unwrap();
        assert!(local.starts_with("srv_"), "{local}");
        assert_eq!(local_config(&hub).await.as_deref(), Some("http"));

        // The owner gives the share another endpoint.
        follower.sync(vec![grant("charts", "r2")]).await;
        let alias = follower.alias("charts").await.unwrap();
        assert_ne!(alias, "charts");
        assert_eq!(
            hub.remote_owner(&alias),
            Some((HostId::new("host_a"), "charts".to_owned()))
        );
        assert_eq!(hub.upstream_revision(&alias).await.as_deref(), Some("r2"));
        assert_eq!(hub.server_identity("charts").await.unwrap(), local);
        assert_eq!(local_config(&hub).await.as_deref(), Some("http"));
        assert!(!hub.is_remote("charts"), "the old binding went");

        // Replaced again: it stays on its alias.
        follower.sync(vec![grant("charts", "r3")]).await;
        assert_eq!(follower.alias("charts").await, Some(alias.clone()));
        assert_eq!(hub.server_identity("charts").await.unwrap(), local);

        // Withdrawn: only the binding goes.
        follower.sync(Vec::new()).await;
        assert!(!hub.is_remote(&alias));
        assert_eq!(hub.server_identity("charts").await.unwrap(), local);
        assert_eq!(local_config(&hub).await.as_deref(), Some("http"));
    }

    #[tokio::test]
    async fn withdrawing_a_share_a_server_here_took_the_name_of_keeps_the_server() {
        let hub = memory_hub().await;
        let follower = Follower::new(&hub);
        follower.sync(vec![grant("charts", "r1")]).await;
        hub.upsert(local_charts()).await.unwrap();
        let local = hub.server_identity("charts").await.unwrap();
        // Withdrawn before any rebind: the server here keeps running.
        follower.sync(Vec::new()).await;
        assert_eq!(hub.server_identity("charts").await.unwrap(), local);
        assert_eq!(local_config(&hub).await.as_deref(), Some("http"));
        assert!(!hub.is_remote("charts"));
        // And a share never binds over it.
        assert!(
            !hub.register_shared(
                "charts",
                HostId::new("host_a"),
                "charts",
                Some("r9".into()),
                Arc::new(Offline),
            )
            .await
        );
        assert_eq!(local_config(&hub).await.as_deref(), Some("http"));
    }

    fn peer(host: &str, key: u8) -> Peer {
        Peer {
            host: HostId::new(host),
            name: host.into(),
            noise_public: [key; KEY_LEN],
            endpoints: vec!["10.0.0.2:7000".into(), "relay:https://c.example".into()],
            machine_id: Some("machine_a".into()),
            relay: Some("https://c.example".into()),
            device_id: None,
            online: true,
        }
    }

    #[test]
    fn a_discovery_result_and_its_retry_cannot_cross_an_account_change() {
        let directory = PeerDirectory::new();
        let devices = Arc::new(DeviceRegistry::in_memory());
        directory.attach_devices(devices.clone());
        let first = SessionIdentity {
            connect_url: "https://c.example".into(),
            user_id: "one".into(),
            device_id: "d".into(),
            machine_id: "m".into(),
            sign_in_id: "first".into(),
        };
        let second = SessionIdentity {
            user_id: "two".into(),
            sign_in_id: "second".into(),
            ..first.clone()
        };
        devices.init_connect_owner(Some(first.clone()));
        let old = || vec![peer("old", 1)];
        assert!(directory.replace_connect(&devices, &first, old));
        assert!(devices.is_admitted(&[1; KEY_LEN]));
        devices.set_connect_owner(Some(second.clone()));
        directory.retry_pending();
        assert!(!devices.is_admitted(&[1; KEY_LEN]));
        assert!(directory.peers().is_empty());

        assert!(directory.replace_connect(&devices, &second, || vec![peer("new", 2)]));
        assert!(!directory.replace_connect(&devices, &first, old));
        assert_eq!(directory.peers(), vec![peer("new", 2)]);
        assert!(devices.is_admitted(&[2; KEY_LEN]));
        assert!(!devices.is_admitted(&[1; KEY_LEN]));
    }

    #[test]
    fn peers_register_as_scopeless_hosts_and_sources_are_independent() {
        let directory = PeerDirectory::new();
        let devices = Arc::new(DeviceRegistry::in_memory());
        directory.attach_devices(Arc::clone(&devices));
        let changes = directory.subscribe();
        directory.replace_source("connect", vec![peer("host_a", 1)]);
        directory.replace_source("static", vec![peer("host_b", 2)]);
        assert!(changes.has_changed().unwrap());
        let a = devices.authorization(&[1; KEY_LEN]).expect("registered");
        assert_eq!(a.role, Role::Host);
        assert!(a.scopes.is_empty(), "a peer daemon holds no client scopes");
        assert_eq!(a.machine, Some(HostId::new("host_a")));
        assert_eq!(
            devices.scopes_for_key(&[1; KEY_LEN]),
            None,
            "a host is not a client"
        );
        assert!(devices.authorization(&[3; KEY_LEN]).is_none());
        directory.replace_source("connect", Vec::new());
        assert!(devices.authorization(&[1; KEY_LEN]).is_none());
        assert!(devices.authorization(&[2; KEY_LEN]).is_some());
        assert_eq!(directory.peers().len(), 1);
    }

    #[test]
    fn a_paired_client_key_is_never_reroled_into_a_peer() {
        let directory = PeerDirectory::new();
        let devices = Arc::new(DeviceRegistry::in_memory());
        devices
            .insert_direct([1; KEY_LEN], vec![rein_protocol::PairScope::View])
            .expect("persist");
        directory.attach_devices(Arc::clone(&devices));
        directory.replace_source("connect", vec![peer("host_a", 1)]);
        assert_eq!(
            devices.authorization(&[1; KEY_LEN]).unwrap().role,
            Role::Client
        );
        directory.replace_source("connect", Vec::new());
        assert!(
            devices.authorization(&[1; KEY_LEN]).is_some(),
            "removing a peer must not delete a client entry"
        );
    }

    #[test]
    fn a_client_insert_never_overwrites_a_peer_daemon_entry() {
        // Regression for E6: a key that is a peer daemon must stay a host.
        // Re-roling it into a client breaks the MCP tunnel authorisation.
        let devices = DeviceRegistry::in_memory();
        devices
            .register_host(HostId::new("host_a"), [1; KEY_LEN], None)
            .expect("persist");
        devices
            .insert_scoped("phone", [1; KEY_LEN], vec![rein_protocol::PairScope::View])
            .expect("persist");
        let auth = devices
            .authorization(&[1; KEY_LEN])
            .expect("still registered");
        assert_eq!(auth.role, Role::Host);
        assert!(auth.scopes.is_empty(), "a host holds no client scopes");
    }

    #[test]
    fn a_revoked_peer_does_not_survive_a_restart() {
        // Regression for E5: the previous directory is in memory, so after a
        // restart the before/after diff keeps the persisted host entry. The
        // first authoritative peer report must remove and revoke it.
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("devices.json");
        {
            let devices = DeviceRegistry::open(&path);
            devices
                .register_host(HostId::new("host_a"), [1; KEY_LEN], None)
                .expect("persist");
            devices
                .register_host(HostId::new("host_gone"), [2; KEY_LEN], None)
                .expect("persist");
        }
        let devices = Arc::new(DeviceRegistry::open(&path));
        // H2: a persisted host loads unverified, so it is not admitted until
        // its authoritative source reports it.
        assert!(devices.keys().contains(&[2; KEY_LEN]));
        assert!(devices.authorization(&[2; KEY_LEN]).is_none());
        let service = Arc::new(SecureService::new(
            rein_transport::server::SecureOptions::new(
                DeviceIdentity::generate().expect("identity"),
            )
            .with_policy(rein_transport::server_session::PairingPolicy::new([
                [1; KEY_LEN],
                [2; KEY_LEN],
            ])),
        ));
        let directory = PeerDirectory::new();
        directory.attach_devices(Arc::clone(&devices));
        directory.attach_secure(Arc::clone(&service));
        // Nothing has reported yet: startup must not wipe the persisted hosts
        // before connect has had a chance to answer, but it must not admit them
        // either.
        assert!(devices.keys().contains(&[2; KEY_LEN]));
        assert!(devices.authorization(&[2; KEY_LEN]).is_none());
        directory.replace_source("connect", vec![peer("host_a", 1)]);
        assert!(devices.authorization(&[1; KEY_LEN]).is_some());
        assert!(
            devices.authorization(&[2; KEY_LEN]).is_none(),
            "a revoked peer daemon survived the restart"
        );
        assert!(!service.is_allowed(&[2; KEY_LEN]));
    }

    #[test]
    fn endpoints_skip_the_relay_and_tailnet_addresses_are_detected() {
        assert_eq!(
            endpoint_urls(&peer("host_a", 1)),
            vec!["ws://10.0.0.2:7000/secure-mcp".to_owned()]
        );
        assert!(is_tailnet("100.101.102.103:7000"));
        assert!(!is_tailnet("100.200.1.1:7000"));
        assert!(!is_tailnet("192.168.1.2:7000"));
    }
}
