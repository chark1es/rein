//! The relay: authenticated WebSockets, opaque frame routing and presence.
//!
//! `rein-connect` never inspects a data payload. It authorises a session when a
//! client sends an [`RelayFrameKind::Open`] frame, remembers which daemon owns
//! the target machine, and from then on forwards bytes by `conn_id` (ADR-010).
//! The only structured frame is the open, whose payload names the machine; the
//! relay fills in the authenticated device id before forwarding, so a client
//! cannot impersonate another device.
//!
//! Every socket is watched (ADR-089): the relay pings it every 15 s and drops
//! one it has heard nothing from for 45 s, so a sleeping laptop does not stay
//! "online" and its sessions end at the other side. A slow peer never ends a
//! session either: data it cannot take right now is dropped and the Noise
//! session layer retransmits it. Nothing that routes a frame ever waits on a
//! slow socket ([`outbox`]). A restarting relay closes every socket with code
//! 1012 so peers reconnect at once without counting a failure.
//!
//! Logging is metadata-only: conn ids and machine ids are fine, payloads are
//! never formatted.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Arc, RwLock as StdRwLock};
use std::time::Duration;

use axum::body::Bytes;
use axum::extract::Query;
use axum::extract::ws::{CloseFrame, Message, Utf8Bytes, WebSocketUpgrade};
use axum::http::HeaderMap;
use axum::response::Response;
use chrono::{DateTime, Utc};
use futures::{Sink, SinkExt as _, Stream, StreamExt as _};
use rein_protocol::{
    ConnectErrorBody, PresenceUpdate, RelayFrame, RelayFrameKind, RelayOpen, RelayServerEvent,
    RelayService,
};
use serde::Deserialize;
use tokio::sync::{Notify, RwLock, mpsc, oneshot, watch};
use tokio::time::Instant;
use uuid::Uuid;

use crate::api::{AppState, ClientIp};
use crate::error::{AppError, Result};
use crate::store::Authenticated;

pub mod activity;
pub mod credentials;
pub mod outbox;

pub use credentials::{
    CREDENTIAL_CLOSE_CODE, CredentialEnd, CredentialWatch, recheck_credentials,
    spawn_credential_recheck, spawn_family_revocations,
};

pub use outbox::{
    CONTROL_QUEUE_DEPTH, Enqueued, MIN_QUEUE_BYTES, Outbox, PeerSender, SendBudget, frame_cost,
    outbox,
};

/// How many sockets one person's device may hold at once (browser tabs). The
/// oldest goes when another opens. A daemon always has exactly one.
pub const MAX_CLIENT_SOCKETS_PER_DEVICE: usize = 8;

/// How long a stopping relay waits for its sockets to close (ADR-089).
pub const DRAIN_TIMEOUT: Duration = Duration::from_secs(10);

/// How long one socket write may take before the socket counts as broken.
pub const WRITE_TIMEOUT: Duration = Duration::from_secs(20);

/// How long a restarting relay tries to deliver its 1012 close.
const CLOSE_TIMEOUT: Duration = Duration::from_secs(1);

/// One deadline for both credential reads and the retry delay. Bound the
/// queue for a daemon's presence lock independently of the database too.
const RECHECK_TIMEOUT: Duration = Duration::from_secs(10);

/// How the relay watches one socket it cannot otherwise see.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Liveness {
    /// How often the relay sends a WebSocket ping.
    pub ping_every: Duration,
    /// How long the socket may stay silent (no frame of any kind) before the
    /// relay drops it.
    pub idle_timeout: Duration,
    /// How often a connected daemon's `last_seen_at` is written.
    pub heartbeat_every: Duration,
}

impl Liveness {
    /// The relay's production timings.
    pub const RELAY: Self = Self {
        ping_every: Duration::from_secs(rein_protocol::RELAY_PING_INTERVAL_SECS),
        idle_timeout: Duration::from_secs(rein_protocol::RELAY_IDLE_TIMEOUT_SECS),
        heartbeat_every: Duration::from_secs(60),
    };
}

/// One live peer on the relay.
#[derive(Clone, Debug)]
pub struct Peer {
    /// Device id.
    pub device_id: Uuid,
    /// Identity of this WebSocket. A hello or close from an older socket
    /// cannot speak for the connection that replaced it, and frames are
    /// routed to the socket that opened a session, not just to its device.
    pub connection_id: Uuid,
    /// Whether this socket promised a relay hello in its connect query. A
    /// connection that does not is a build that predates hellos.
    pub announces_hello: bool,
    /// Owner.
    pub user_id: Uuid,
    /// Machine, for a daemon.
    pub machine_id: Option<Uuid>,
    /// `daemon|desktop|mobile|web`.
    pub kind: String,
    /// Outbound queues, read by the socket's one writer.
    pub tx: PeerSender,
    /// When this socket registered.
    pub connected_at: DateTime<Utc>,
}

impl Peer {
    /// Whether this socket belongs to a daemon, whose presence is per device.
    pub fn is_daemon(&self) -> bool {
        self.kind == "daemon"
    }
}

/// One client/daemon session.
#[derive(Clone, Debug)]
pub struct Session {
    /// Routing key.
    pub conn_id: String,
    /// Client device.
    pub client_device_id: Uuid,
    /// Daemon device.
    pub daemon_device_id: Uuid,
    /// Machine.
    pub machine_id: Uuid,
    /// Owner.
    pub user_id: Uuid,
    /// The client's socket when the session opened.
    ///
    /// A session belongs to the two sockets that opened it, not only to their
    /// devices: a reconnect replaces the socket, and a session left behind must
    /// not route to the replacement under its old `conn_id`. Two tabs of one
    /// browser are two sockets of one device; each only reaches its own
    /// sessions.
    pub client_connection: Uuid,
    /// The daemon's socket when the session opened.
    pub daemon_connection: Uuid,
}

impl Session {
    /// The other end of the session from `connection`, if it is one end.
    pub fn partner_of(&self, connection: Uuid) -> Option<Uuid> {
        if connection == self.client_connection {
            Some(self.daemon_connection)
        } else if connection == self.daemon_connection {
            Some(self.client_connection)
        } else {
            None
        }
    }
}

/// What closing one socket did to the relay.
pub struct Unregistered {
    /// Whether this socket was still registered. Only a live socket's close
    /// says anything about the device's presence.
    pub live: bool,
    /// Sessions opened on this socket. The caller tells each partner they are
    /// gone; the device's own presence is untouched when `live` is false.
    pub sessions: Vec<Session>,
}

/// A replacement can take over while the previous socket drains. Forget
/// only our own generation on exit or cancellation.
struct GenerationGuard<'a> {
    generations: &'a StdRwLock<HashMap<Uuid, u64>>,
    device: Uuid,
    generation: u64,
}

impl Drop for GenerationGuard<'_> {
    fn drop(&mut self) {
        let mut generations = write_lock(self.generations);
        if generations.get(&self.device) == Some(&self.generation) {
            generations.remove(&self.device);
        }
    }
}

/// The connected sockets, by connection, device, account and machine.
///
/// Every lookup a frame, a presence broadcast or a machine list makes goes
/// through an index, never a scan of every peer on the relay (ADR-127).
#[derive(Debug, Default)]
struct PeerTable {
    by_connection: HashMap<Uuid, Peer>,
    /// Each device's sockets, oldest first.
    by_device: HashMap<Uuid, Vec<Uuid>>,
    /// Each account's sockets.
    by_user: HashMap<Uuid, HashSet<Uuid>>,
    /// Each machine's daemon sockets, oldest first.
    by_machine: HashMap<Uuid, Vec<Uuid>>,
}

impl PeerTable {
    /// Adds a socket and returns the ones it pushed out.
    ///
    /// A daemon is one presence, so its newest socket replaces any older one.
    /// A person's device may hold several (two tabs of the browser app) up to
    /// [`MAX_CLIENT_SOCKETS_PER_DEVICE`]; the oldest goes beyond that.
    fn insert(&mut self, peer: Peer) -> Vec<Peer> {
        let keep = if peer.is_daemon() {
            0
        } else {
            MAX_CLIENT_SOCKETS_PER_DEVICE - 1
        };
        let mut evicted = Vec::new();
        loop {
            let oldest = match self.by_device.get(&peer.device_id) {
                Some(connections) if connections.len() > keep => connections[0],
                _ => break,
            };
            if let Some(old) = self.remove(oldest) {
                evicted.push(old);
            }
        }
        self.by_device
            .entry(peer.device_id)
            .or_default()
            .push(peer.connection_id);
        self.by_user
            .entry(peer.user_id)
            .or_default()
            .insert(peer.connection_id);
        if let Some(machine_id) = peer.machine_id {
            self.by_machine
                .entry(machine_id)
                .or_default()
                .push(peer.connection_id);
        }
        self.by_connection.insert(peer.connection_id, peer);
        evicted
    }

    fn remove(&mut self, connection: Uuid) -> Option<Peer> {
        let peer = self.by_connection.remove(&connection)?;
        fn forget<K: std::hash::Hash + Eq>(
            map: &mut HashMap<K, Vec<Uuid>>,
            key: K,
            connection: Uuid,
        ) {
            if let Some(connections) = map.get_mut(&key) {
                connections.retain(|known| *known != connection);
                if connections.is_empty() {
                    map.remove(&key);
                }
            }
        }
        forget(&mut self.by_device, peer.device_id, connection);
        if let Some(machine_id) = peer.machine_id {
            forget(&mut self.by_machine, machine_id, connection);
        }
        if let Some(connections) = self.by_user.get_mut(&peer.user_id) {
            connections.remove(&connection);
            if connections.is_empty() {
                self.by_user.remove(&peer.user_id);
            }
        }
        Some(peer)
    }

    /// Every socket of one account.
    fn of_user(&self, user_id: Uuid) -> impl Iterator<Item = &Peer> {
        self.by_user
            .get(&user_id)
            .into_iter()
            .flatten()
            .filter_map(|connection| self.by_connection.get(connection))
    }

    /// The newest daemon socket serving one machine.
    fn of_machine(&self, machine_id: Uuid) -> Option<&Peer> {
        self.by_machine
            .get(&machine_id)?
            .last()
            .and_then(|connection| self.by_connection.get(connection))
    }

    /// How many entries the indexes hold, for tests: each must shrink back
    /// to nothing once every socket is gone.
    #[cfg(test)]
    fn index_sizes(&self) -> [usize; 4] {
        [
            self.by_connection.len(),
            self.by_device.len(),
            self.by_user.len(),
            self.by_machine.len(),
        ]
    }

    fn get(&self, connection: Uuid) -> Option<&Peer> {
        self.by_connection.get(&connection)
    }

    fn of_device(&self, device_id: Uuid) -> impl Iterator<Item = &Peer> {
        self.by_device
            .get(&device_id)
            .into_iter()
            .flatten()
            .filter_map(|connection| self.by_connection.get(connection))
    }

    fn newest(&self, device_id: Uuid) -> Option<&Peer> {
        self.by_device
            .get(&device_id)?
            .last()
            .and_then(|connection| self.by_connection.get(connection))
    }
}

/// `last_seen_at` refreshes waiting to be written, the latest per daemon.
///
/// A daemon socket's read loop never awaits the database: it leaves its
/// heartbeat here and one background writer per hub writes them. The map has
/// at most one entry per daemon, so it is bounded by the connected daemons.
#[derive(Debug, Default)]
struct HeartbeatQueue {
    /// Device to (the socket that sent it, when it last heard from it).
    pending: std::sync::Mutex<HashMap<Uuid, (Uuid, DateTime<Utc>)>>,
    wake: Notify,
    started: std::sync::atomic::AtomicBool,
    #[cfg(test)]
    batches: AtomicU64,
    written: AtomicU64,
    failed: AtomicU64,
    timed_out: AtomicU64,
    dropped: AtomicU64,
}

impl HeartbeatQueue {
    fn pending(&self) -> std::sync::MutexGuard<'_, HashMap<Uuid, (Uuid, DateTime<Utc>)>> {
        self.pending
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    fn take(&self) -> Vec<(Uuid, DateTime<Utc>)> {
        self.pending()
            .drain()
            .map(|(device, (_, at))| (device, at))
            .collect()
    }
}

/// At most this many daemons' heartbeats wait at once; past it a heartbeat
/// is skipped (the next one a minute later tries again).
pub const HEARTBEAT_QUEUE_CAP: usize = 10_000;

/// How long one heartbeat write may take before it is given up.
pub const HEARTBEAT_WRITE_TIMEOUT: Duration = Duration::from_secs(5);

/// Limit how many presence rows a single statement can lock.
const HEARTBEAT_BATCH: usize = 256;
const HEARTBEAT_GATHER: Duration = Duration::from_millis(20);

/// Writes queued heartbeats for as long as the process runs.
async fn write_heartbeats(queue: Arc<HeartbeatQueue>, store: crate::store::Store) {
    loop {
        queue.wake.notified().await;
        // Heartbeats are a minute apart. Give nearby arrivals a chance
        // to share one statement, even when Postgres answers at once.
        tokio::time::sleep(HEARTBEAT_GATHER).await;
        for batch in queue.take().chunks(HEARTBEAT_BATCH) {
            #[cfg(test)]
            queue.batches.fetch_add(1, Ordering::Relaxed);
            let count = batch.len() as u64;
            // Never put a failed batch back over fresher queued work.
            match tokio::time::timeout(HEARTBEAT_WRITE_TIMEOUT, store.touch_presence_batch(batch))
                .await
            {
                Ok(Ok(written)) => {
                    queue.written.fetch_add(written, Ordering::Relaxed);
                }
                Ok(Err(error)) => {
                    queue.failed.fetch_add(count, Ordering::Relaxed);
                    tracing::debug!(count, code = %error.body().code, "presence heartbeats not written");
                }
                Err(_) => {
                    queue.timed_out.fetch_add(count, Ordering::Relaxed);
                    tracing::debug!(count, "presence heartbeat batch timed out");
                }
            }
        }
    }
}

/// Active relay sessions indexed by `conn_id` and by each endpoint's socket id,
/// so socket disconnect is O(sessions on that socket) instead of scanning every
/// session on the relay.
#[derive(Debug, Default)]
struct SessionTable {
    by_id: HashMap<String, Session>,
    by_connection: HashMap<Uuid, HashSet<String>>,
}

impl SessionTable {
    fn get(&self, conn_id: &str) -> Option<&Session> {
        self.by_id.get(conn_id)
    }

    fn contains_key(&self, conn_id: &str) -> bool {
        self.by_id.contains_key(conn_id)
    }

    #[cfg(test)]
    fn len(&self) -> usize {
        self.by_id.len()
    }

    #[cfg(test)]
    fn is_empty(&self) -> bool {
        self.by_id.is_empty()
    }

    #[cfg(test)]
    fn keys(&self) -> impl Iterator<Item = &String> {
        self.by_id.keys()
    }

    fn insert(&mut self, conn_id: String, session: Session) {
        if let Some(previous) = self.by_id.insert(conn_id.clone(), session.clone()) {
            self.unindex_session(&previous);
        }
        self.by_connection
            .entry(session.client_connection)
            .or_default()
            .insert(conn_id.clone());
        self.by_connection
            .entry(session.daemon_connection)
            .or_default()
            .insert(conn_id);
    }

    fn remove(&mut self, conn_id: &str) -> Option<Session> {
        let session = self.by_id.remove(conn_id)?;
        self.unindex_session(&session);
        Some(session)
    }

    fn remove_for_connection(&mut self, connection: Uuid) -> Vec<Session> {
        let Some(conn_ids) = self.by_connection.remove(&connection) else {
            return Vec::new();
        };
        let mut removed = Vec::with_capacity(conn_ids.len());
        for conn_id in conn_ids {
            if let Some(session) = self.by_id.remove(&conn_id) {
                if let Some(other) = session.partner_of(connection) {
                    self.unindex_connection(other, &conn_id);
                }
                removed.push(session);
            }
        }
        removed
    }

    fn remove_where(&mut self, mut predicate: impl FnMut(&Session) -> bool) -> Vec<Session> {
        let ids: Vec<String> = self
            .by_id
            .iter()
            .filter(|(_, session)| predicate(session))
            .map(|(conn_id, _)| conn_id.clone())
            .collect();
        ids.into_iter()
            .filter_map(|conn_id| self.remove(&conn_id))
            .collect()
    }

    fn unindex_session(&mut self, session: &Session) {
        self.unindex_connection(session.client_connection, &session.conn_id);
        if session.daemon_connection != session.client_connection {
            self.unindex_connection(session.daemon_connection, &session.conn_id);
        }
    }

    fn unindex_connection(&mut self, connection: Uuid, conn_id: &str) {
        if let Some(ids) = self.by_connection.get_mut(&connection) {
            ids.remove(conn_id);
            if ids.is_empty() {
                self.by_connection.remove(&connection);
            }
        }
    }
}

fn read_lock<T>(lock: &StdRwLock<T>) -> std::sync::RwLockReadGuard<'_, T> {
    lock.read().unwrap_or_else(|poisoned| poisoned.into_inner())
}

fn write_lock<T>(lock: &StdRwLock<T>) -> std::sync::RwLockWriteGuard<'_, T> {
    lock.write()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Counts one open socket for the drain; dropping it uncounts.
pub struct SocketGuard(Arc<watch::Sender<usize>>);

impl Drop for SocketGuard {
    fn drop(&mut self) {
        self.0.send_modify(|open| *open = open.saturating_sub(1));
    }
}

/// Peers and sessions. All methods are async and lock-free at the await points
/// that send to a peer: the maps are only read for a target id.
#[derive(Debug)]
pub struct RelayHub {
    peers: StdRwLock<PeerTable>,
    sessions: StdRwLock<SessionTable>,
    /// The generation of each connected device's current connection, set on
    /// every register. A presence write reads it under the device's lock, so
    /// a socket a reconnect already replaced cannot report the device offline
    /// after the replacement published it online. Generations come from one
    /// relay-wide counter and are never reused, so a device's entry is dropped
    /// with its last socket once its writer drains (ADR-127). A later socket
    /// never matches an older one's number.
    generations: StdRwLock<HashMap<Uuid, u64>>,
    /// Last generation that actually published online, independent of a
    /// replacement still checking credentials. Access under the presence lock.
    published: StdRwLock<HashMap<Uuid, u64>>,
    next_generation: AtomicU64,
    /// One presence lock per device: presence is read, checked and written as
    /// one step, so online and offline updates cannot pass each other. An
    /// entry lives only while a guard holds or waits for it.
    presence_locks: PresenceLocks,
    /// Guest HTTP exchanges: the browser request waiting on a daemon's answer
    /// and any answer whose body is still arriving in chunks.
    ///
    /// Both live under one lock because a cleanup that removed the waiter but
    /// missed its body would leave a chunked answer assembling forever. One
    /// lock makes a forgotten exchange either wholly present or wholly gone.
    guests: RwLock<GuestBook>,
    /// What each connected daemon said, or promised to say, on its relay
    /// hello.
    ///
    /// The state belongs to one WebSocket, not to the device: a reconnecting
    /// daemon starts again from what its own handshake promised, so a stale
    /// hello from the previous socket can neither announce for it nor hold an
    /// upload open. A daemon that did not announce a feature keeps the older
    /// path for it; nothing here is inferred from how long a peer takes to
    /// answer.
    features: StdRwLock<HashMap<Uuid, PeerHello>>,
    /// One lock per machine around reading and sending its daemon a snapshot,
    /// so an older read can never be sent after a newer one (ADR-097). An
    /// entry lives only while a guard holds or waits for it.
    snapshots: SnapshotLocks,
    /// A test's hold on the next device-list publication.
    publication_hold: std::sync::Mutex<Option<PublicationHold>>,
    /// A test's hold on the next socket, after it authenticated and before
    /// it registers.
    registration_hold: std::sync::Mutex<Option<PublicationHold>>,
    /// Wakes every guest exchange that is waiting for a peer's hello.
    greeted_now: Notify,
    /// Data frames dropped because their target was too slow.
    dropped: AtomicU64,
    /// How many `last_seen_at` heartbeats connected daemons have queued.
    heartbeats: AtomicU64,
    /// Heartbeats waiting for the background writer.
    heartbeat_queue: Arc<HeartbeatQueue>,
    /// Set once the relay starts shutting down, to the seconds its daemons
    /// should spread their return over (0 leaves it to them).
    shutdown: watch::Sender<Option<u32>>,
    /// How many socket tasks are still running, for the drain.
    sockets: Arc<watch::Sender<usize>>,
    /// The sign-in each live socket was opened with (ADR-218).
    credentials: credentials::CredentialBook,
    /// Every computer's activity frames waiting for the database, one queue
    /// per computer across its sockets (ADR-218).
    pub activity: activity::ActivityHub,
    /// Opens being authorised against the database at once, relay-wide
    /// (ADR-218); see [`RelayHub::with_open_authorisations`].
    open_authorisations: Arc<tokio::sync::Semaphore>,
    /// Holds `/relay` upgrades just after they are counted, for tests.
    #[cfg(test)]
    auth_gate: std::sync::Mutex<Option<AuthGate>>,
    /// Holds a replacement after eviction, before the credential re-check.
    #[cfg(test)]
    recheck_hold: std::sync::Mutex<Option<PublicationHold>>,
    /// Skips the credential re-check after registering, for unit tests that
    /// serve sockets without a database.
    #[cfg(test)]
    pub(crate) assume_credentials_live: std::sync::atomic::AtomicBool,
}

/// A test's hold on one publication: `reached` fires once it read its list,
/// `release` lets it send.
#[doc(hidden)]
#[derive(Clone, Debug, Default)]
pub struct PublicationHold {
    /// Fires when the publication has read its list and is parked.
    pub reached: Arc<Notify>,
    /// Lets the parked publication send.
    pub release: Arc<Notify>,
}

/// The per-machine snapshot locks; see [`RelayHub::snapshot_guard`].
type SnapshotLocks = Arc<std::sync::Mutex<HashMap<Uuid, Arc<tokio::sync::Mutex<()>>>>>;

/// The per-device presence locks; see [`RelayHub::presence_guard`].
type PresenceLocks = SnapshotLocks;

/// One device's presence lock, held. Like [`SnapshotGuard`], dropping it
/// forgets the device when nobody else holds or waits for the lock, so the
/// map does not grow with every device that ever connected.
#[derive(Debug)]
pub struct PresenceGuard {
    _held: SnapshotGuard,
}

/// One machine's snapshot lock, held. Dropping it releases the lock and,
/// when nobody else holds or waits for it, forgets the machine, so the map
/// does not grow with every machine the relay ever served.
#[derive(Debug)]
pub struct SnapshotGuard {
    held: Option<tokio::sync::OwnedMutexGuard<()>>,
    lock: Arc<tokio::sync::Mutex<()>>,
    machine_id: Uuid,
    locks: SnapshotLocks,
}

impl Drop for SnapshotGuard {
    fn drop(&mut self) {
        drop(self.held.take());
        let mut locks = self
            .locks
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        // A waiter clones the lock under this same map lock before it waits,
        // so two references (the map's and this guard's) mean nobody else
        // holds or wants it.
        if Arc::strong_count(&self.lock) == 2
            && locks
                .get(&self.machine_id)
                .is_some_and(|entry| Arc::ptr_eq(entry, &self.lock))
        {
            locks.remove(&self.machine_id);
        }
    }
}

/// A test's hold on `/relay` upgrades: `reached` fires when one is parked,
/// `release` lets it go on.
#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub(crate) struct AuthGate {
    pub(crate) reached: Arc<Notify>,
    pub(crate) release: Arc<Notify>,
}

impl Default for RelayHub {
    fn default() -> Self {
        Self {
            peers: StdRwLock::default(),
            sessions: StdRwLock::default(),
            generations: StdRwLock::default(),
            published: StdRwLock::default(),
            next_generation: AtomicU64::new(0),
            presence_locks: PresenceLocks::default(),
            guests: RwLock::default(),
            features: StdRwLock::default(),
            snapshots: SnapshotLocks::default(),
            publication_hold: std::sync::Mutex::default(),
            registration_hold: std::sync::Mutex::default(),
            greeted_now: Notify::new(),
            dropped: AtomicU64::new(0),
            heartbeats: AtomicU64::new(0),
            heartbeat_queue: Arc::default(),
            shutdown: watch::Sender::new(None),
            sockets: Arc::new(watch::Sender::new(0)),
            credentials: credentials::CredentialBook::default(),
            activity: activity::ActivityHub::default(),
            open_authorisations: Arc::new(tokio::sync::Semaphore::new(DEFAULT_OPEN_AUTHORISATIONS)),
            #[cfg(test)]
            auth_gate: std::sync::Mutex::default(),
            #[cfg(test)]
            recheck_hold: std::sync::Mutex::default(),
            #[cfg(test)]
            assume_credentials_live: std::sync::atomic::AtomicBool::new(false),
        }
    }
}

/// The relay's hello state for one peer connection.
#[derive(Clone, Debug)]
struct PeerHello {
    /// The socket this state belongs to.
    connection: Uuid,
    state: HelloState,
}

/// What a peer connection has said about its hello.
#[derive(Clone, Debug)]
enum HelloState {
    /// The connect query promised a hello on this socket.
    Expected,
    /// The hello arrived, with the features it named.
    Greeted(Vec<String>),
    /// The socket was opened by a build that predates hellos.
    PreHello,
}

/// What a connected daemon can do about a chunked guest upload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum GuestAdmission {
    /// This connection's hello names the admission feature.
    Announced,
    /// This connection predates hellos, or its hello omitted the feature.
    Legacy,
    /// This connection promised a hello that has not arrived (or went away
    /// before it did). An upload must not stream in this state.
    Unknown,
}

/// One daemon connection a guest exchange is pinned to.
///
/// A device may reconnect while a browser request is in flight, and the new
/// socket starts with its own hello and no admission. An exchange therefore
/// names the exact connection it began with: capability, admission, its request
/// frames and every body chunk travel to that socket or the exchange fails as
/// retryable, never to a socket the daemon has only just opened.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct DaemonLink {
    /// The daemon device.
    pub device_id: Uuid,
    /// The WebSocket this exchange belongs to.
    pub connection_id: Uuid,
}

/// The error for a guest exchange whose daemon socket is gone: `replaced` when
/// a newer socket from the same daemon is live, otherwise the daemon is offline.
fn lost_link_error(replaced: bool) -> AppError {
    if replaced {
        AppError::unavailable(
            "guest_connection_replaced",
            "the machine reconnected; try again",
        )
    } else {
        AppError::unavailable("peer_offline", "the other device is not connected")
    }
}

/// A browser request and the chunked answers being assembled for it.
#[derive(Debug, Default)]
struct GuestBook {
    /// Exchanges waiting for a daemon's answer, by request id.
    waiters: HashMap<String, GuestWaiter>,
    /// Answers whose body is still arriving in chunks, by request id.
    bodies: HashMap<String, GuestBody>,
}

/// One browser request waiting for a specific daemon's answer.
#[derive(Debug)]
struct GuestWaiter {
    /// The daemon connection the exchange was sent to. An answer from another
    /// device, or from a later socket of the same daemon, is rejected: neither
    /// can describe an exchange it never received.
    daemon: DaemonLink,
    tx: oneshot::Sender<rein_protocol::GuestHttpResponse>,
    /// Sent once the daemon accepts a chunked body; dropped untouched when the
    /// daemon refuses, so the proxy never uploads a byte it was not asked for.
    admission: Option<oneshot::Sender<()>>,
}

/// One guest exchange as the proxy sees it: the daemon's go-ahead and its
/// answer.
pub struct GuestExchange {
    /// Resolves when the daemon accepts the upload, or closes when it answers
    /// first (a refusal) or forgets the exchange.
    pub admission: oneshot::Receiver<()>,
    /// The daemon's final answer.
    pub response: oneshot::Receiver<rein_protocol::GuestHttpResponse>,
}

/// A chunked guest answer in progress.
#[derive(Debug)]
struct GuestBody {
    daemon: DaemonLink,
    response: rein_protocol::GuestHttpResponse,
    next_seq: u64,
}

impl RelayHub {
    /// Creates an empty hub.
    pub fn new() -> Self {
        Self::default()
    }

    /// Registers a peer.
    ///
    /// A daemon's new socket replaces its older one: presence is per daemon.
    /// A person's device keeps its other sockets (two browser tabs), up to
    /// [`MAX_CLIENT_SOCKETS_PER_DEVICE`]. A replaced socket's queue closes, so
    /// its writer ends and the socket closes.
    ///
    /// The replacement also resets what the relay knows about a daemon's
    /// hello: capability is a property of the socket, and the new socket has
    /// not spoken yet. Returns the generation this connection now owns; a
    /// presence write checks it so an older socket cannot publish after it.
    pub async fn register(&self, peer: Peer) -> u64 {
        let device_id = peer.device_id;
        let connection = peer.connection_id;
        if peer.is_daemon() {
            let state = if peer.announces_hello {
                HelloState::Expected
            } else {
                HelloState::PreHello
            };
            // Publish the new capability before the peer becomes routable. A
            // guest request in this gap must see "unknown", never the previous
            // socket's hello.
            write_lock(&self.features).insert(device_id, PeerHello { connection, state });
        }
        let generation = self.next_generation.fetch_add(1, Ordering::Relaxed) + 1;
        let evicted = {
            // The generation is published in the same critical section as the
            // socket, so a disconnect cannot fall between them and leave a
            // generation behind for a socket it already dropped.
            let mut peers = write_lock(&self.peers);
            let evicted = peers.insert(peer);
            write_lock(&self.generations).insert(device_id, generation);
            evicted
        };
        // A replaced socket is let go explicitly: its writer stops and any
        // guest exchange parked on its queue fails at once, even though that
        // exchange still holds a clone of its sender.
        for old in evicted {
            old.tx.release();
        }
        // A waiter for the previous connection re-reads the new one, which
        // starts from what its own handshake promised.
        self.greeted_now.notify_waiters();
        generation
    }

    /// The generation of one device's current connection.
    pub async fn generation(&self, device_id: Uuid) -> u64 {
        read_lock(&self.generations)
            .get(&device_id)
            .copied()
            .unwrap_or(0)
    }

    /// Whether `generation` still owns this device's presence.
    ///
    /// A presence write asks this while holding the device's presence lock: a
    /// connection that has been replaced must not publish online or offline
    /// after the replacement did.
    pub async fn owns_presence(&self, device_id: Uuid, generation: u64) -> bool {
        self.generation(device_id).await == generation
    }

    /// Called under the presence lock when committing to the online write
    /// and broadcast. A registration alone cannot take over offline cleanup.
    fn publish_online(&self, device: Uuid, generation: u64) -> GenerationGuard<'_> {
        write_lock(&self.published).insert(device, generation);
        GenerationGuard {
            generations: &self.published,
            device,
            generation,
        }
    }

    /// Only the most recent publisher may now send the offline update.
    pub async fn may_publish_offline(&self, device_id: Uuid, generation: u64) -> bool {
        read_lock(&self.published).get(&device_id) == Some(&generation)
    }

    /// Drops a device's generation once it has no socket left.
    fn forget_generation_if_gone(&self, device_id: Uuid, peers: &PeerTable) {
        if peers.newest(device_id).is_none() {
            write_lock(&self.generations).remove(&device_id);
        }
    }

    /// Waits for the device's presence lock.
    ///
    /// The caller holds it across the presence read, its generation check and
    /// the write, so a closing socket and its replacement cannot interleave
    /// their online/offline updates.
    pub async fn presence_guard(&self, device_id: Uuid) -> PresenceGuard {
        let lock = Arc::clone(
            self.presence_locks
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry(device_id)
                .or_default(),
        );
        let held = Arc::clone(&lock).lock_owned().await;
        PresenceGuard {
            _held: SnapshotGuard {
                held: Some(held),
                lock,
                machine_id: device_id,
                locks: Arc::clone(&self.presence_locks),
            },
        }
    }

    /// Removes a peer and the sessions opened on its socket. Returns what that
    /// close means for the caller: whether the socket was still registered,
    /// and the sessions whose partners must be told.
    ///
    /// A daemon socket that a reconnect already replaced is no longer
    /// registered, so its close does not report the device offline or erase
    /// the new connection's capability. Its sessions still go, though: they
    /// were opened on a socket that is gone, and leaving them would route
    /// frames to the replacement under a `conn_id` it never opened.
    pub async fn unregister(&self, device_id: Uuid, connection: Uuid) -> Unregistered {
        self.unregister_for_drain(device_id, connection).0
    }

    fn unregister_for_drain(
        &self,
        device_id: Uuid,
        connection: Uuid,
    ) -> (Unregistered, Option<GenerationGuard<'_>>) {
        // The check and the removal are one critical section, so a socket that
        // reconnects in this instant cannot be erased by the old one closing.
        let (removed, draining) = {
            let mut peers = write_lock(&self.peers);
            let removed = peers.remove(connection);
            let mut draining = None;
            if let Some(peer) = &removed {
                if peer.is_daemon() {
                    draining = read_lock(&self.generations)
                        .get(&device_id)
                        .map(|&generation| GenerationGuard {
                            generations: &self.generations,
                            device: device_id,
                            generation,
                        });
                } else {
                    self.forget_generation_if_gone(device_id, &peers);
                }
            }
            (removed, draining)
        };
        if let Some(peer) = &removed {
            peer.tx.release();
        }
        let live = removed.is_some();
        if live {
            let mut features = write_lock(&self.features);
            // A newer connection may have registered since the peers lock was
            // released; only its own hello state may be removed.
            if features
                .get(&device_id)
                .is_some_and(|hello| hello.connection == connection)
            {
                features.remove(&device_id);
            }
        }
        // A waiter that was still hoping for this peer's hello re-checks and
        // keeps waiting for the grace it was given; no one is left asleep.
        self.greeted_now.notify_waiters();
        let sessions = write_lock(&self.sessions).remove_for_connection(connection);
        (Unregistered { live, sessions }, draining)
    }

    /// Tells each session's other end that the session is gone.
    ///
    /// `closed_connection` names the socket that went away, so the partner is
    /// the other socket, never the one that is closing.
    pub async fn close_partners(&self, closed_connection: Uuid, sessions: Vec<Session>) {
        for session in sessions {
            let Some(other) = session.partner_of(closed_connection) else {
                continue;
            };
            let _ = self
                .send_to(
                    other,
                    RelayServerEvent::Frame {
                        frame: RelayFrame::close(session.conn_id.clone()),
                    },
                )
                .await;
        }
    }

    /// Ends every session to a machine, and every peer session its daemon
    /// opened, telling both ends. Used when the machine is switched off
    /// (ADR-057); its daemon stays connected for presence and its host list.
    pub async fn close_machine_sessions(&self, machine_id: Uuid, daemon: Option<Uuid>) {
        let closed = write_lock(&self.sessions).remove_where(|session| {
            session.machine_id == machine_id
                || daemon.is_some_and(|daemon| session.client_device_id == daemon)
        });
        for session in closed {
            for connection in [session.client_connection, session.daemon_connection] {
                let _ = self
                    .send_to(
                        connection,
                        RelayServerEvent::Frame {
                            frame: RelayFrame::close(session.conn_id.clone()),
                        },
                    )
                    .await;
            }
        }
    }

    /// Drops every connection and session of one account (ADR-068).
    ///
    /// Used after the account is deleted. Removing a peer drops the hub's only
    /// sender for its socket, so the socket's writer ends, sends a close and
    /// the socket's read loop stops. Its own cleanup then finds the peer gone
    /// and writes no presence or audit row for the deleted account. Returns
    /// how many sockets were dropped.
    pub async fn disconnect_user(&self, user_id: Uuid) -> usize {
        let dropped = self
            .drop_peers(|peers| {
                peers
                    .of_user(user_id)
                    .map(|peer| peer.connection_id)
                    .collect()
            })
            .await;
        let _ = write_lock(&self.sessions).remove_where(|session| session.user_id == user_id);
        dropped.len()
    }

    /// Drops every socket of these devices and every relay session they are
    /// part of, telling each session's other end (ADR-127).
    ///
    /// Used when a device is revoked or signs out: the token it connected
    /// with is dead, so its open sockets must not keep relaying frames,
    /// pinging, or (for a daemon) sending alerts and holding its machine
    /// online. Its sockets' own cleanup finds them gone and writes no
    /// presence; the revocation already recorded the device offline. Returns
    /// the dropped sockets.
    pub async fn disconnect_devices(&self, device_ids: &[Uuid]) -> Vec<Peer> {
        if device_ids.is_empty() {
            return Vec::new();
        }
        let dropped = self
            .drop_peers(|peers| {
                device_ids
                    .iter()
                    .flat_map(|device| peers.of_device(*device))
                    .map(|peer| peer.connection_id)
                    .collect()
            })
            .await;
        let closed = write_lock(&self.sessions).remove_where(|session| {
            device_ids.contains(&session.client_device_id)
                || device_ids.contains(&session.daemon_device_id)
        });
        for session in closed {
            let survivor = if device_ids.contains(&session.client_device_id) {
                session.daemon_connection
            } else {
                session.client_connection
            };
            let _ = self
                .send_to(
                    survivor,
                    RelayServerEvent::Frame {
                        frame: RelayFrame::close(session.conn_id.clone()),
                    },
                )
                .await;
        }
        dropped
    }

    /// Removes the sockets `select` names, lets their writers go and forgets
    /// their hello state and, for a device with no socket left, its
    /// generation.
    async fn drop_peers(&self, select: impl FnOnce(&PeerTable) -> Vec<Uuid>) -> Vec<Peer> {
        let dropped: Vec<Peer> = {
            let mut peers = write_lock(&self.peers);
            let ids = select(&peers);
            let dropped: Vec<Peer> = ids.into_iter().filter_map(|id| peers.remove(id)).collect();
            for peer in &dropped {
                self.forget_generation_if_gone(peer.device_id, &peers);
            }
            dropped
        };
        for peer in &dropped {
            peer.tx.release();
        }
        {
            let mut features = write_lock(&self.features);
            for peer in &dropped {
                if features
                    .get(&peer.device_id)
                    .is_some_and(|hello| hello.connection == peer.connection_id)
                {
                    features.remove(&peer.device_id);
                }
            }
        }
        self.greeted_now.notify_waiters();
        dropped
    }

    /// Whether a device has at least one connected socket.
    pub async fn online(&self, device_id: Uuid) -> bool {
        read_lock(&self.peers).newest(device_id).is_some()
    }

    /// How many sockets a device holds.
    pub async fn sockets_of(&self, device_id: Uuid) -> usize {
        read_lock(&self.peers).of_device(device_id).count()
    }

    /// Holds `machine_id`'s snapshot lock: read its devices and send them
    /// while holding it.
    pub async fn snapshot_guard(&self, machine_id: Uuid) -> SnapshotGuard {
        let lock = Arc::clone(
            self.snapshots
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner())
                .entry(machine_id)
                .or_default(),
        );
        let held = Arc::clone(&lock).lock_owned().await;
        SnapshotGuard {
            held: Some(held),
            lock,
            machine_id,
            locks: Arc::clone(&self.snapshots),
        }
    }

    /// Holds the next device-list publication after it read the list and
    /// before it sends it, for tests that race a change against it.
    #[doc(hidden)]
    pub fn hold_next_publication(&self) -> PublicationHold {
        let hold = PublicationHold::default();
        *self
            .publication_hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hold.clone());
        hold
    }

    /// Where a publication parks when a test asked it to.
    /// Holds the next relay socket after it authenticated and before it
    /// registers, for tests that race a revocation against it.
    #[doc(hidden)]
    pub fn hold_next_registration(&self) -> PublicationHold {
        let hold = PublicationHold::default();
        *self
            .registration_hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hold.clone());
        hold
    }

    /// Where a socket parks before registering when a test asked it to.
    async fn registration_checkpoint(&self) {
        let hold = self
            .registration_hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(hold) = hold {
            hold.reached.notify_one();
            hold.release.notified().await;
        }
    }

    pub(crate) async fn publication_checkpoint(&self) {
        let hold = self
            .publication_hold
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(hold) = hold {
            hold.reached.notify_one();
            hold.release.notified().await;
        }
    }

    /// How many machines have a snapshot lock right now: one per machine
    /// whose guard is held or awaited, none once they are all released.
    #[doc(hidden)]
    pub fn snapshot_locks(&self) -> usize {
        self.snapshots
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Records the features a peer announced on its relay hello.
    ///
    /// The hello names the socket that sent it, so a late hello from a socket
    /// that was replaced cannot announce for the live one. Every waiter is
    /// woken, not just one: two guest requests may be waiting on the same
    /// peer.
    ///
    /// Returns whether the hello was this device's live socket's.
    pub async fn announce(
        &self,
        device_id: Uuid,
        connection: Uuid,
        hello: rein_protocol::RelayHello,
    ) -> bool {
        let mut features = write_lock(&self.features);
        let Some(peer) = features.get_mut(&device_id) else {
            return false;
        };
        if peer.connection != connection {
            return false;
        }
        peer.state = HelloState::Greeted(hello.features);
        drop(features);
        self.greeted_now.notify_waiters();
        true
    }

    /// Whether one connected peer announced a feature.
    ///
    /// A peer that is gone, that has not sent its hello yet, or whose socket
    /// predates hellos advertises nothing.
    pub async fn advertises(&self, device_id: Uuid, feature: &str) -> bool {
        read_lock(&self.features)
            .get(&device_id)
            .is_some_and(|peer| match &peer.state {
                HelloState::Greeted(features) => features.iter().any(|known| known == feature),
                HelloState::Expected | HelloState::PreHello => false,
            })
    }

    /// The daemon's live connection, if it is online.
    ///
    /// A guest exchange names this link, so every frame it sends afterwards is
    /// addressed to the socket that existed when it began instead of whichever
    /// one happens to be current.
    pub async fn link(&self, device_id: Uuid) -> Option<DaemonLink> {
        read_lock(&self.peers)
            .newest(device_id)
            .map(|peer| DaemonLink {
                device_id,
                connection_id: peer.connection_id,
            })
    }

    /// What one daemon connection can do about a chunked guest upload, waiting
    /// briefly for a hello it promised.
    ///
    /// A daemon that has just opened its socket may not have sent its hello
    /// yet, and treating that instant as an older build would let an upload
    /// start before a current daemon could admit it. A connection that
    /// promised a hello and has not sent one is [`GuestAdmission::Unknown`]:
    /// the caller must not stream a body, and may ask the browser to retry.
    /// Only a socket that predates hellos, or whose hello omitted the feature,
    /// keeps the bounded legacy path.
    ///
    /// The answer is about `link` alone. A socket that replaced it has said
    /// nothing, so the exchange is unknown (`retryable`), never legacy: a chunk
    /// must never reach a connection whose hello and admission it never had.
    pub async fn guest_admission(&self, link: DaemonLink, grace: Duration) -> GuestAdmission {
        let deadline = tokio::time::Instant::now() + grace;
        loop {
            // Register this waiter before reading the state. `notify_waiters`
            // keeps no permit for a later waiter, so a hello published between
            // the read and the wait would otherwise be missed by this one and
            // by every other waiter that happened to check first.
            let notified = self.greeted_now.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if let Some(admission) = self.admission_of(link).await {
                return admission;
            }
            let remaining = deadline.saturating_duration_since(tokio::time::Instant::now());
            if remaining.is_zero() {
                // One last read at the deadline: a hello that arrived in this
                // final instant is the answer, not a timeout.
                return self
                    .admission_of(link)
                    .await
                    .unwrap_or(GuestAdmission::Unknown);
            }
            if tokio::time::timeout(remaining, notified).await.is_err() {
                return self
                    .admission_of(link)
                    .await
                    .unwrap_or(GuestAdmission::Unknown);
            }
        }
    }

    /// The admission answer for one connection right now, or `None` while its
    /// promised hello has still not arrived.
    async fn admission_of(&self, link: DaemonLink) -> Option<GuestAdmission> {
        let features = read_lock(&self.features);
        let Some(peer) = features.get(&link.device_id) else {
            return Some(GuestAdmission::Unknown);
        };
        if peer.connection != link.connection_id {
            // This socket was replaced (or is gone); silence from the new one
            // is not this exchange's hello.
            return Some(GuestAdmission::Unknown);
        }
        match &peer.state {
            HelloState::Greeted(features)
                if features
                    .iter()
                    .any(|known| known == rein_protocol::RELAY_FEATURE_GUEST_ADMISSION) =>
            {
                Some(GuestAdmission::Announced)
            }
            HelloState::Greeted(_) => Some(GuestAdmission::Legacy),
            HelloState::PreHello => Some(GuestAdmission::Legacy),
            HelloState::Expected => None,
        }
    }

    /// Whether the daemon for a machine is connected.
    pub async fn machine_online(&self, machine_id: Uuid) -> bool {
        self.machine_online_since(machine_id).await.is_some()
    }

    /// When the daemon for a machine connected, if it is connected now.
    pub async fn machine_online_since(&self, machine_id: Uuid) -> Option<DateTime<Utc>> {
        read_lock(&self.peers)
            .of_machine(machine_id)
            .map(|peer| peer.connected_at)
    }

    /// The caller's connected machines, each with when its daemon connected.
    pub async fn online_machines(&self, user_id: Uuid) -> HashMap<Uuid, DateTime<Utc>> {
        read_lock(&self.peers)
            .of_user(user_id)
            .filter_map(|peer| peer.machine_id.map(|machine| (machine, peer.connected_at)))
            .collect()
    }

    /// Registers a session and forwards its open frame to the daemon socket
    /// the session names, without waiting.
    ///
    /// A daemon socket that is gone answers `daemon_offline`; one with
    /// [`outbox::OPEN_ALLOWANCE`] opens already waiting answers
    /// `relay_backpressure`, and that socket and its other sessions stay up.
    /// Either way the session is not kept, and the caller tells the client
    /// under the open's `conn_id`.
    pub async fn open(&self, session: Session, frame: RelayFrame) -> Result<()> {
        let conn_id = session.conn_id.clone();
        let daemon_connection = session.daemon_connection;
        {
            let mut sessions = write_lock(&self.sessions);
            if sessions.contains_key(&conn_id) {
                return Err(AppError::conflict(
                    "conn_id_in_use",
                    "a session with this conn_id already exists",
                ));
            }
            sessions.insert(conn_id.clone(), session);
        }
        if let Err(error) = self
            .send_to(daemon_connection, RelayServerEvent::Frame { frame })
            .await
        {
            write_lock(&self.sessions).remove(&conn_id);
            if error.body().code == "peer_offline" {
                return Err(AppError::unavailable(
                    "daemon_offline",
                    "the machine's daemon is not connected",
                ));
            }
            return Err(error);
        }
        Ok(())
    }

    /// A hub that authorises at most `permits` opens against the database
    /// at once, relay-wide (at least one). The relay passes half its database
    /// pool, so one socket's pending opens (at most [`MAX_PENDING_OPENS`])
    /// cannot take every connection from sign-ins, alerts and the rest.
    pub fn with_open_authorisations(permits: usize) -> Self {
        Self {
            open_authorisations: Arc::new(tokio::sync::Semaphore::new(permits.max(1))),
            ..Self::default()
        }
    }

    /// The permits open authorisations take; holding them holds every open
    /// before its database check, for tests.
    pub fn open_authorisations(&self) -> &Arc<tokio::sync::Semaphore> {
        &self.open_authorisations
    }

    /// Whether a session with this `conn_id` is registered.
    pub fn has_session(&self, conn_id: &str) -> bool {
        read_lock(&self.sessions).contains_key(conn_id)
    }

    /// Routes a data or close frame from one socket to the other end of its
    /// session. Never waits.
    ///
    /// Only the two sockets that opened a session may use its `conn_id`. A
    /// data frame the other end has no room for is dropped, not answered with
    /// an error: the session stays open and the Noise layer retransmits. The
    /// only error that ends a session here is `peer_offline`, when the other
    /// end's socket is gone. A close is never dropped and arrives after the
    /// data queued before it.
    pub async fn route(&self, from_connection: Uuid, frame: RelayFrame) -> Result<()> {
        self.route_frame(from_connection, frame)
            .await
            .map_err(|(_, error)| error)
    }

    /// Internal routing helper that returns `(conn_id, AppError)` on error so
    /// the read loop avoids cloning `conn_id` on every data frame.
    async fn route_frame(
        &self,
        from_connection: Uuid,
        frame: RelayFrame,
    ) -> std::result::Result<(), (String, AppError)> {
        let target = {
            let sessions = read_lock(&self.sessions);
            let Some(session) = sessions.get(&frame.conn_id) else {
                return Err((
                    frame.conn_id,
                    AppError::not_found("session_not_found", "no relay session with this conn_id"),
                ));
            };
            let Some(target) = session.partner_of(from_connection) else {
                return Err((
                    frame.conn_id,
                    AppError::forbidden(
                        "session_forbidden",
                        "this socket is not part of this relay session",
                    ),
                ));
            };
            target
        };
        if frame.kind == RelayFrameKind::Close {
            let conn_id = frame.conn_id;
            write_lock(&self.sessions).remove(&conn_id);
            // A close carries nothing but its conn_id: whatever the peer put
            // in it is not forwarded. The other end may already be gone; the
            // close is done either way.
            let _ = self
                .send_to(
                    target,
                    RelayServerEvent::Frame {
                        frame: RelayFrame::close(conn_id),
                    },
                )
                .await;
            return Ok(());
        }
        match self.route_data_inner(target, frame) {
            Ok(_) => Ok(()),
            Err(conn_id) => {
                let mut sessions = write_lock(&self.sessions);
                if sessions
                    .get(&conn_id)
                    .is_some_and(|current| current.partner_of(target).is_some())
                {
                    sessions.remove(&conn_id);
                }
                Err((conn_id, peer_offline()))
            }
        }
    }

    /// Queues one data frame for a socket if its data lane has room now, or
    /// drops it. Never waits: the caller is usually a socket's read loop,
    /// which other sessions share.
    pub async fn route_data(&self, target: Uuid, frame: RelayFrame) -> Enqueued {
        match self.route_data_inner(target, frame) {
            Ok(outcome) => outcome,
            Err(_) => Enqueued::Gone,
        }
    }

    /// Fast-path data enqueue without cloning `PeerSender` or `conn_id` on the
    /// common `Queued` path. Returns `Err(conn_id)` when the target socket is
    /// gone so `route_frame` can clean up the session without cloning `conn_id`
    /// up front.
    fn route_data_inner(
        &self,
        target: Uuid,
        frame: RelayFrame,
    ) -> std::result::Result<Enqueued, String> {
        let result = {
            let peers = read_lock(&self.peers);
            let Some(peer) = peers.get(target) else {
                return Err(frame.conn_id);
            };
            // `try_send_data` only touches this peer's `SendBudget` mutex and
            // channel, never any hub lock, so calling it directly under the
            // peers read lock avoids cloning 4 `Arc`s per data frame.
            peer.tx.try_send_data(frame)
        };
        match result {
            Ok(()) => Ok(Enqueued::Queued),
            Err((Enqueued::Dropped, frame)) => {
                let total = self.dropped.fetch_add(1, Ordering::Relaxed) + 1;
                tracing::debug!(
                    conn_id = %frame.conn_id,
                    bytes = frame_cost(&frame),
                    total,
                    "relay dropped a data frame for a slow peer"
                );
                Ok(Enqueued::Dropped)
            }
            Err((_, frame)) => Err(frame.conn_id),
        }
    }

    /// How many data frames this hub dropped for slow peers.
    pub fn dropped_frames(&self) -> u64 {
        self.dropped.load(Ordering::Relaxed)
    }

    /// How many `last_seen_at` heartbeats connected daemons have queued.
    pub fn heartbeats(&self) -> u64 {
        self.heartbeats.load(Ordering::Relaxed)
    }

    /// Drops a socket's waiting heartbeat when that socket ends: its offline
    /// write is the last word, and a retired socket keeps nothing queued.
    pub fn forget_heartbeat(&self, device_id: Uuid, connection: Uuid) {
        let mut pending = self.heartbeat_queue.pending();
        if pending
            .get(&device_id)
            .is_some_and(|(owner, _)| *owner == connection)
        {
            pending.remove(&device_id);
        }
    }

    /// How many heartbeats are waiting for the background writer.
    pub fn heartbeats_pending(&self) -> usize {
        self.heartbeat_queue.pending().len()
    }

    /// How many presence rows heartbeats actually advanced.
    pub fn heartbeats_written(&self) -> u64 {
        self.heartbeat_queue.written.load(Ordering::Relaxed)
    }

    /// Device updates lost to database errors, excluding timeouts.
    pub fn heartbeats_failed(&self) -> u64 {
        self.heartbeat_queue.failed.load(Ordering::Relaxed)
    }

    /// Device updates whose statement missed its deadline.
    pub fn heartbeats_timed_out(&self) -> u64 {
        self.heartbeat_queue.timed_out.load(Ordering::Relaxed)
    }

    /// Device updates refused because the pending queue was full.
    pub fn heartbeats_dropped(&self) -> u64 {
        self.heartbeat_queue.dropped.load(Ordering::Relaxed)
    }

    /// Leaves a daemon's `last_seen_at` refresh for the background writer,
    /// which it starts on first use. Never waits: a later heartbeat for the
    /// same daemon replaces one that is still waiting.
    pub fn queue_heartbeat(
        &self,
        store: &crate::store::Store,
        device_id: Uuid,
        connection: Uuid,
        at: DateTime<Utc>,
    ) {
        self.heartbeats.fetch_add(1, Ordering::Relaxed);
        let queue = &self.heartbeat_queue;
        {
            let mut pending = queue.pending();
            let full = pending.len() >= HEARTBEAT_QUEUE_CAP;
            match pending.get_mut(&device_id) {
                Some(latest) => {
                    if at >= latest.1 {
                        *latest = (connection, at);
                    }
                }
                None if full => {
                    queue.dropped.fetch_add(1, Ordering::Relaxed);
                    tracing::debug!(%device_id, "presence heartbeat skipped: queue full");
                    return;
                }
                None => {
                    pending.insert(device_id, (connection, at));
                }
            }
        }
        if !queue.started.swap(true, Ordering::SeqCst) {
            tokio::spawn(write_heartbeats(Arc::clone(queue), store.clone()));
        }
        queue.wake.notify_one();
    }

    /// Sends an event to one socket now, or not at all.
    pub async fn send_to(&self, connection: Uuid, event: RelayServerEvent) -> Result<()> {
        let outcome = {
            let peers = read_lock(&self.peers);
            let Some(peer) = peers.get(connection) else {
                return Err(peer_offline());
            };
            peer.tx.try_send(event)
        };
        enqueued(outcome)
    }

    /// Sends an event to every socket of one device now, without waiting.
    ///
    /// Succeeds when at least one socket took it. A device whose every queue
    /// is full answers `relay_backpressure` instead of buffering without
    /// bound.
    pub async fn send(&self, device_id: Uuid, event: RelayServerEvent) -> Result<()> {
        let peers = read_lock(&self.peers);
        let mut iter = peers.of_device(device_id).peekable();
        let mut outcome = Err(peer_offline());
        let mut event = Some(event);
        while let Some(peer) = iter.next() {
            let item = if iter.peek().is_none() {
                event.take().expect("last target")
            } else {
                event.as_ref().expect("event").clone()
            };
            match enqueued(peer.tx.try_send(item)) {
                Ok(()) => outcome = Ok(()),
                Err(error) if outcome.is_err() && error.body().code == "relay_backpressure" => {
                    outcome = Err(error);
                }
                Err(_) => {}
            }
        }
        outcome
    }

    /// Sends an event to one pinned daemon connection, waiting up to `wait`
    /// for room in its data lane.
    ///
    /// Only a guest exchange's own HTTP task calls this, so its wait holds up
    /// nobody else. Guest requests and chunks are charged like session data,
    /// so a stalled daemon bounds what the relay holds for it.
    ///
    /// The write fails retryably once that socket is no longer the live peer,
    /// so an exchange whose connection was replaced never delivers a chunk (or
    /// a cancel) to the socket that replaced it. The check is made after the
    /// wait, right before the commit: a frame that waited for room may have
    /// waited long enough for the connection to be replaced, and entering the
    /// old queue then would deliver it to a socket the daemon has dropped.
    pub async fn send_wait_to(
        &self,
        link: DaemonLink,
        event: RelayServerEvent,
        wait: Duration,
    ) -> Result<()> {
        let tx = self.link_sender(link).await?;
        let room = match tx.reserve_until(&event, Instant::now() + wait).await {
            Ok(room) => room,
            Err(Enqueued::Gone) if !self.is_live(link).await => {
                return Err(self.link_lost(link).await);
            }
            Err(outcome) => return enqueued(outcome),
        };
        // No await between this check and the commit: the replacement either
        // committed before the check (and this frame is refused) or after
        // (and it was already committed to the old queue, which holds it).
        if !self.is_live(link).await {
            drop(room);
            return Err(self.link_lost(link).await);
        }
        enqueued(room.send(event))
    }

    /// Whether `link` is still the device's live connection.
    /// Why a guest exchange's connection is no longer usable: a newer socket
    /// replaced it (retry reaches the new one), or the daemon went offline.
    async fn link_lost(&self, link: DaemonLink) -> AppError {
        lost_link_error(read_lock(&self.peers).newest(link.device_id).is_some())
    }

    async fn is_live(&self, link: DaemonLink) -> bool {
        read_lock(&self.peers)
            .newest(link.device_id)
            .is_some_and(|peer| peer.connection_id == link.connection_id)
    }

    /// The outbound queues of one exact connection, while it is still live.
    async fn link_sender(&self, link: DaemonLink) -> Result<PeerSender> {
        let peers = read_lock(&self.peers);
        match peers.newest(link.device_id) {
            Some(peer) if peer.connection_id == link.connection_id => Ok(peer.tx.clone()),
            newest => Err(lost_link_error(newest.is_some())),
        }
    }

    /// Sends a relay error to one socket, scoped to a session when `conn_id`
    /// is given, ignoring failures.
    pub async fn send_error_to(
        &self,
        connection: Uuid,
        conn_id: Option<String>,
        code: &str,
        message: &str,
    ) {
        let _ = self
            .send_to(
                connection,
                RelayServerEvent::Error {
                    conn_id,
                    error: ConnectErrorBody::new(code, message, None),
                },
            )
            .await;
    }

    /// Broadcasts an event to every socket of one user, without waiting on a
    /// slow one.
    pub async fn broadcast_user(&self, user_id: Uuid, event: RelayServerEvent) {
        let peers = read_lock(&self.peers);
        let mut iter = peers.of_user(user_id).peekable();
        let mut event = Some(event);
        while let Some(peer) = iter.next() {
            let item = if iter.peek().is_none() {
                event.take().expect("last target")
            } else {
                event.as_ref().expect("event").clone()
            };
            let _ = peer.tx.try_send(item);
        }
    }

    /// The account's daemons, one socket each (ADR-135): a daemon's newest
    /// socket replaces its older ones when it registers
    /// ([`PeerTable::insert`]), and should two ever be listed for one
    /// device, only the newest is kept, so each daemon is told once.
    pub fn daemons_of_user(&self, user_id: Uuid) -> Vec<Peer> {
        let mut newest: HashMap<Uuid, Peer> = HashMap::new();
        for peer in read_lock(&self.peers)
            .of_user(user_id)
            .filter(|peer| peer.is_daemon())
        {
            match newest.get(&peer.device_id) {
                Some(kept) if kept.connected_at >= peer.connected_at => {}
                _ => {
                    newest.insert(peer.device_id, peer.clone());
                }
            }
        }
        newest.into_values().collect()
    }

    /// Broadcasts presence for a machine to the owner's devices.
    pub async fn broadcast_presence(&self, user_id: Uuid, update: PresenceUpdate) {
        self.broadcast_user(user_id, RelayServerEvent::Presence { presence: update })
            .await;
    }

    pub async fn daemon_for_machine(&self, machine_id: Uuid) -> Option<Uuid> {
        read_lock(&self.peers)
            .of_machine(machine_id)
            .map(|peer| peer.device_id)
    }

    /// Starts the shutdown: every socket closes with code 1012 and new relay
    /// connections are refused (ADR-089).
    ///
    /// The close says how far apart the daemons should come back, by how many
    /// there are now.
    pub fn begin_shutdown(&self) {
        let daemons = self
            .peers
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .by_machine
            .len();
        self.shutdown.send_replace(Some(restart_spread(daemons)));
    }

    /// Whether the relay is shutting down.
    pub fn shutting_down(&self) -> bool {
        self.shutdown.borrow().is_some()
    }

    /// A receiver that is set when the relay starts shutting down.
    pub fn shutdown_signal(&self) -> watch::Receiver<Option<u32>> {
        self.shutdown.subscribe()
    }

    /// Parks every later `/relay` upgrade right after it is counted.
    #[cfg(test)]
    pub(crate) fn gate_authentication(&self) -> AuthGate {
        let gate = AuthGate::default();
        *self.auth_gate.lock().unwrap() = Some(gate.clone());
        gate
    }

    #[cfg(test)]
    async fn wait_at_auth_gate(&self) {
        let gate = self.auth_gate.lock().unwrap().clone();
        if let Some(gate) = gate {
            gate.reached.notify_one();
            gate.release.notified().await;
        }
    }

    /// Counts one running socket task until the guard drops.
    pub fn track_socket(&self) -> SocketGuard {
        self.sockets.send_modify(|open| *open += 1);
        SocketGuard(Arc::clone(&self.sockets))
    }

    /// How many socket tasks are still running.
    pub fn open_sockets(&self) -> usize {
        *self.sockets.borrow()
    }

    /// Waits until every socket task has finished, cleanup included.
    pub async fn drained(&self) {
        let mut open = self.sockets.subscribe();
        let _ = open.wait_for(|open| *open == 0).await;
    }

    /// Registers one guest HTTP exchange before it is sent to a daemon.
    ///
    /// The waiter is bound to that exact connection; [`Self::complete_guest`]
    /// ignores an answer from any other device or socket.
    pub async fn expect_guest(
        &self,
        request_id: &str,
        link: DaemonLink,
    ) -> oneshot::Receiver<rein_protocol::GuestHttpResponse> {
        self.expect_guest_exchange(request_id, link).await.response
    }

    /// Registers one guest exchange that may carry an upload body.
    ///
    /// The returned admission resolves when the daemon accepts the link, the
    /// browser and the budget. A refusal answers the exchange instead, which
    /// closes the admission without a go-ahead. Everything this exchange sends
    /// and receives is addressed to `link`, so a socket the daemon replaced
    /// mid-upload can neither receive its chunks nor answer it.
    pub async fn expect_guest_exchange(&self, request_id: &str, link: DaemonLink) -> GuestExchange {
        let (tx, response) = oneshot::channel();
        let (admit_tx, admission) = oneshot::channel();
        self.guests.write().await.waiters.insert(
            request_id.to_owned(),
            GuestWaiter {
                daemon: link,
                tx,
                admission: Some(admit_tx),
            },
        );
        GuestExchange {
            admission,
            response,
        }
    }

    /// Delivers one daemon's go-ahead for a chunked guest body.
    ///
    /// Returns false when there is no waiter, the answer already arrived, or
    /// the go-ahead came from another device or connection than the one asked.
    pub async fn admit_guest(&self, from: DaemonLink, request_id: &str) -> bool {
        let mut book = self.guests.write().await;
        let Some(waiter) = book.waiters.get_mut(request_id) else {
            return false;
        };
        if waiter.daemon != from {
            return false;
        }
        // One admission per exchange; a second frame cannot restart an upload.
        let Some(admission) = waiter.admission.take() else {
            return false;
        };
        admission.send(()).is_ok()
    }

    /// Delivers a daemon's guest answer to the waiting browser request.
    ///
    /// Returns false when there is no waiter, or when the answer came from a
    /// device other than the one the request was sent to.
    pub async fn complete_guest(
        &self,
        from: DaemonLink,
        response: rein_protocol::GuestHttpResponse,
    ) -> bool {
        let mut book = self.guests.write().await;
        if !book
            .waiters
            .get(&response.request_id)
            .is_some_and(|waiter| waiter.daemon == from)
        {
            tracing::warn!("ignored a guest answer from a connection that was not asked");
            return false;
        }
        if response.chunked {
            book.bodies.insert(
                response.request_id.clone(),
                GuestBody {
                    daemon: from,
                    response,
                    next_seq: 0,
                },
            );
            return true;
        }
        let Some(waiter) = book.waiters.remove(&response.request_id) else {
            return false;
        };
        drop(book);
        let _ = waiter.tx.send(response);
        true
    }

    /// Adds one slice to a chunked guest answer, completing it on the last.
    pub async fn complete_guest_chunk(
        &self,
        from: DaemonLink,
        chunk: rein_protocol::GuestHttpChunk,
    ) -> bool {
        let mut book = self.guests.write().await;
        let Some(body) = book.bodies.get_mut(&chunk.request_id) else {
            return false;
        };
        if body.daemon != from {
            tracing::warn!("ignored a guest chunk from the wrong connection");
            return false;
        }
        if chunk.seq != body.next_seq {
            book.bodies.remove(&chunk.request_id);
            return false;
        }
        body.next_seq += 1;
        if body.response.body.len().saturating_add(chunk.body.len())
            > rein_protocol::GUEST_MAX_EXCHANGE_BYTES
        {
            // The answer is unusable; drop both halves together so no chunk can
            // keep assembling and no waiter holds a body that will never finish.
            book.bodies.remove(&chunk.request_id);
            book.waiters.remove(&chunk.request_id);
            return false;
        }
        body.response.body.extend_from_slice(&chunk.body);
        if !chunk.last {
            return true;
        }
        let Some(body) = book.bodies.remove(&chunk.request_id) else {
            return false;
        };
        let Some(waiter) = book.waiters.remove(&chunk.request_id) else {
            return false;
        };
        drop(book);
        let _ = waiter.tx.send(body.response);
        true
    }

    /// Drops a waiter and any half-arrived body that will never be answered.
    pub async fn forget_guest(&self, request_id: &str) {
        let mut book = self.guests.write().await;
        book.waiters.remove(request_id);
        book.bodies.remove(request_id);
    }

    /// How many guest exchanges are waiting for a daemon answer.
    ///
    /// A health check and its tests use this: a failed exchange must leave no
    /// waiter behind.
    pub async fn pending_guests(&self) -> usize {
        self.guests.read().await.waiters.len()
    }

    /// How many chunked answers are still assembling.
    ///
    /// A failed exchange must leave no body behind either, not just no waiter.
    #[doc(hidden)]
    pub async fn pending_guest_bodies(&self) -> usize {
        self.guests.read().await.bodies.len()
    }

    /// Whether a daemon for this machine is connected right now.
    pub async fn daemon_for(&self, machine_id: Uuid) -> Option<Uuid> {
        self.daemon_for_machine(machine_id).await
    }
}

fn peer_offline() -> AppError {
    AppError::unavailable("peer_offline", "the other device is not connected")
}

fn backpressure() -> AppError {
    AppError::unavailable("relay_backpressure", "the other device is too slow")
}

/// What an enqueue outcome means for a caller that needs an answer.
fn enqueued(outcome: Enqueued) -> Result<()> {
    match outcome {
        Enqueued::Queued => Ok(()),
        Enqueued::Dropped => Err(backpressure()),
        Enqueued::Gone => Err(peer_offline()),
    }
}

#[derive(Debug, Deserialize)]
pub struct RelayAuthQuery {
    access_token: Option<String>,
    proof: Option<String>,
    timestamp: Option<i64>,
    nonce: Option<String>,
    /// `1` when the daemon promises a relay hello on this socket.
    #[serde(default)]
    hello: Option<String>,
    /// `1` when the peer reads binary data frames (ADR-211).
    #[serde(default)]
    binary: Option<String>,
}

/// The largest WebSocket message a relay socket accepts: one frame whose
/// payload is `max_frame_bytes`, base64 in JSON, plus room for its envelope.
pub fn max_message_bytes(max_frame_bytes: usize) -> usize {
    max_frame_bytes
        .div_ceil(3)
        .saturating_mul(4)
        .saturating_add(64 * 1024)
}

/// How much one relay socket reads at once.
///
/// The WebSocket layer fills this buffer on the first read and keeps it, so it
/// is what an idle socket costs: at the library's 128 KiB, ten thousand of
/// them held over a gigabyte. A larger frame still gets the room it needs.
const READ_BUFFER_BYTES: usize = 16 * 1024;

/// Applies the relay's message size limit to an upgrade (ADR-089), and the
/// read buffer an idle socket holds.
///
/// A peer that sends a larger message has its socket closed by the WebSocket
/// layer before the message is buffered whole.
pub fn limit_upgrade(ws: WebSocketUpgrade, max_frame_bytes: usize) -> WebSocketUpgrade {
    let limit = max_message_bytes(max_frame_bytes);
    ws.max_message_size(limit)
        .max_frame_size(limit)
        .read_buffer_size(READ_BUFFER_BYTES)
}

/// `GET /relay`: authenticate, then upgrade.
pub async fn upgrade(
    state: AppState,
    client: ClientIp,
    Query(query): Query<RelayAuthQuery>,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    match upgrade_inner(state, client, query, headers, ws).await {
        Ok(response) => Ok(response),
        Err(error) => {
            // Metadata only: the code is stable and contains no token or proof.
            tracing::warn!(
                code = %error.body().code,
                message = %error.body().message,
                "relay connection rejected"
            );
            Err(error)
        }
    }
}

async fn upgrade_inner(
    state: AppState,
    client: ClientIp,
    query: RelayAuthQuery,
    headers: HeaderMap,
    ws: WebSocketUpgrade,
) -> Result<Response> {
    // A relay that is draining takes no new sockets; the peer retries and
    // reaches the instance that replaces this one.
    if state.relay.shutting_down() {
        return Err(restarting_error());
    }
    // Counted for the drain from before authentication, which may wait on the
    // database. A shutdown that starts meanwhile either sees this upgrade
    // refused by the check below, or waits for its socket to get its 1012.
    let counted = state.relay.track_socket();
    #[cfg(test)]
    state.relay.wait_at_auth_gate().await;
    state.rate.check(
        "relay_connect",
        &client.rate_key(),
        state.config.rate_limits.relay_connects_per_minute,
        Duration::from_secs(60),
    )?;

    let token = query
        .access_token
        .clone()
        .or_else(|| bearer(&headers))
        .ok_or_else(|| {
            AppError::unauthorized("token_required", "the relay needs an access token")
        })?;
    let proof = query
        .proof
        .clone()
        .or_else(|| {
            crate::api::proof_header(
                &headers,
                rein_protocol::legacy::PROOF_HEADER,
                rein_protocol::legacy::LEGACY_PROOF_HEADER,
            )
        })
        .ok_or_else(|| AppError::unauthorized("proof_required", "the relay needs a DPoP proof"))?;
    let timestamp = match query.timestamp {
        Some(timestamp) => timestamp,
        None => crate::api::proof_header(
            &headers,
            rein_protocol::legacy::TIMESTAMP_HEADER,
            rein_protocol::legacy::LEGACY_TIMESTAMP_HEADER,
        )
        .and_then(|value| value.parse().ok())
        .ok_or_else(|| {
            AppError::unauthorized("proof_required", "the relay needs a proof timestamp")
        })?,
    };
    let nonce = query
        .nonce
        .clone()
        .or_else(|| {
            crate::api::proof_header(
                &headers,
                rein_protocol::legacy::NONCE_HEADER,
                rein_protocol::legacy::LEGACY_NONCE_HEADER,
            )
        })
        .ok_or_else(|| AppError::unauthorized("proof_required", "the relay needs a proof nonce"))?;

    let claims = crate::jwt::verify_access_token(&state.keystore, &token, Utc::now())?;
    // Opens check their own machine's permissions. The union of all
    // pairing scopes has no bearing on a socket upgrade.
    let authed = state.store.authenticate(&claims).await?;
    let device = &authed.device;
    let public_key = crate::crypto::b64(&device.proof_public_key);
    crate::dpop::verify_proof(
        &crate::dpop::Proof {
            public_key: &public_key,
            method: "GET",
            path: "/relay",
            timestamp,
            nonce: &nonce,
            signature: &proof,
        },
        Utc::now(),
        state.config.dpop_max_skew_secs,
    )?;
    // A device waiting for approval (ADR-121) reaches no computer. Checked
    // before its proof is remembered, so it takes no room in the replay
    // cache (ADR-218).
    if authed.approval.is_some() {
        return Err(crate::api::approval_pending_error());
    }
    if !state.replay.first_use(
        &device.id.to_string(),
        &proof,
        timestamp,
        Utc::now().timestamp(),
    ) {
        return Err(AppError::unauthorized(
            "proof_replayed",
            "this proof was already used",
        ));
    }
    // A current daemon promises a hello on this socket. The marker is part of
    // the connection, so a build that predates hellos (no marker) keeps the
    // legacy upload path while a current one can never be mistaken for it.
    let announces_hello = query.hello.as_deref() == Some("1");
    // A peer that reads binary data frames says so; anyone else keeps JSON
    // (ADR-211).
    let binary_data = query.binary.as_deref() == Some("1");

    let ws = limit_upgrade(ws, state.config.relay_max_frame_bytes);
    // The last check, made while counted: a shutdown that began during
    // authentication refuses this upgrade instead of racing it.
    if state.relay.shutting_down() {
        return Err(restarting_error());
    }
    Ok(ws.on_upgrade(move |socket| async move {
        let _counted = counted;
        let (sink, stream) = socket.split();
        serve_peer(
            state,
            sink,
            stream,
            authed,
            announces_hello,
            binary_data,
            Liveness::RELAY,
        )
        .await;
    }))
}

/// Whether a just-registered socket's device and session are still live.
///
/// Fails closed: if the database cannot answer (after one retry), the socket
/// is dropped and its client reconnects with backoff, rather than a socket
/// that may have been revoked staying up.
async fn credential_still_live(state: &AppState, device_id: Uuid, session_id: Uuid) -> bool {
    #[cfg(test)]
    {
        let hold = state.relay.recheck_hold.lock().unwrap().take();
        if let Some(hold) = hold {
            hold.reached.notify_one();
            hold.release.notified().await;
        }
    }
    #[cfg(test)]
    if state
        .relay
        .assume_credentials_live
        .load(std::sync::atomic::Ordering::Relaxed)
    {
        return true;
    }
    for attempt in 0..2 {
        match state.store.credential_live(device_id, session_id).await {
            Ok(live) => return live,
            Err(error) => {
                tracing::warn!(%device_id, %error, attempt, "could not re-check a relay socket's credential");
                if attempt == 0 {
                    tokio::time::sleep(Duration::from_millis(200)).await;
                }
            }
        }
    }
    false
}

/// The current time at the precision Postgres stores (microseconds), so a
/// time the relay pushes equals the one `/v1/machines` later reads back.
fn stored_now() -> DateTime<Utc> {
    use chrono::SubsecRound as _;
    Utc::now().trunc_subsecs(6)
}

/// What a draining relay answers a new `/relay` upgrade.
fn restarting_error() -> AppError {
    AppError::unavailable(
        rein_protocol::RELAY_RESTART_CLOSE_REASON,
        "the relay is restarting; reconnect in a moment",
    )
}

/// Why a relay socket ended.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SocketEnd {
    /// The peer closed it, or it broke (including a write that took longer
    /// than [`WRITE_TIMEOUT`]).
    Closed,
    /// Nothing arrived for the idle timeout: the peer is asleep or the path is
    /// half-open. The relay dropped it.
    Idle,
    /// The hub let it go: a newer socket of the same daemon replaced it, or
    /// the account was deleted.
    Released,
    /// Its control lane overflowed: the peer stopped reading. The relay
    /// dropped it.
    Overloaded,
    /// The relay is restarting and closed it with code 1012.
    Restarting,
    /// The sign-in it was opened with was revoked or ran out; the relay
    /// closed it with [`CREDENTIAL_CLOSE_CODE`] (ADR-218).
    CredentialEnded,
}

impl SocketEnd {
    /// Stable spelling for audits and logs.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Closed => "closed",
            Self::Idle => "idle",
            Self::Released => "released",
            Self::Overloaded => "overloaded",
            Self::Restarting => "restarting",
            Self::CredentialEnded => "credential_ended",
        }
    }
}

/// Daemons a relay takes back per second after a restart. Each costs some tens
/// of small statements: the connect itself, its snapshot, its published hosts
/// and addresses.
const RESTART_RETURNS_PER_SEC: usize = 200;

/// The longest spread a relay asks for: past it a phone waits too long for a
/// computer that is fine.
const RESTART_SPREAD_MAX_SECS: usize = 60;

/// The seconds `daemons` should spread their return over; 0 for the few that
/// may as well come back at once.
fn restart_spread(daemons: usize) -> u32 {
    let secs = daemons / RESTART_RETURNS_PER_SEC;
    secs.min(RESTART_SPREAD_MAX_SECS) as u32
}

/// The close frame a restarting relay sends.
fn restart_close(spread_secs: u32) -> Message {
    Message::Close(Some(CloseFrame {
        code: rein_protocol::RELAY_RESTART_CLOSE_CODE,
        reason: rein_protocol::relay_restart::relay_restart_reason(spread_secs).into(),
    }))
}

/// The close frame for a socket whose sign-in ended.
fn credential_close(why: CredentialEnd) -> Message {
    Message::Close(Some(CloseFrame {
        code: CREDENTIAL_CLOSE_CODE,
        reason: Utf8Bytes::from_static(why.reason()),
    }))
}

/// Resolves once the relay starts shutting down; never if it cannot.
async fn restarting(shutdown: &mut watch::Receiver<Option<u32>>) {
    if shutdown.wait_for(Option::is_some).await.is_err() {
        std::future::pending::<()>().await;
    }
}

/// How one socket write ended.
enum Written {
    Done,
    Failed,
    Restarting,
}

/// Writes one message, giving up when the relay starts shutting down or the
/// write takes longer than [`WRITE_TIMEOUT`]. A socket whose peer stopped
/// reading cannot hold the writer past either.
async fn write_one<Si>(
    sink: &mut Si,
    message: Message,
    shutdown: &mut watch::Receiver<Option<u32>>,
) -> Written
where
    Si: Sink<Message> + Unpin,
{
    tokio::select! {
        biased;
        () = restarting(shutdown) => Written::Restarting,
        sent = tokio::time::timeout(WRITE_TIMEOUT, sink.send(message)) => match sent {
            Ok(Ok(())) => Written::Done,
            Ok(Err(_)) | Err(_) => Written::Failed,
        },
    }
}

/// The one task that writes to a socket: its queues and its pings, until the
/// queues close, the socket breaks or the relay restarts.
///
/// Each turn takes, in order: a restart, an ended sign-in, a ping that is
/// due, a control event, then data. A queue that never empties therefore
/// cannot delay a ping past its tick, and a restart is seen even in the
/// middle of a stalled write.
async fn write_loop<Si>(
    mut sink: Si,
    mut outbox: Outbox,
    ping_every: Duration,
    mut shutdown: watch::Receiver<Option<u32>>,
    mut ended: watch::Receiver<Option<CredentialEnd>>,
) -> SocketEnd
where
    Si: Sink<Message> + Unpin,
{
    let mut ping = tokio::time::interval_at(Instant::now() + ping_every, ping_every);
    ping.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
    loop {
        let message = tokio::select! {
            biased;
            () = restarting(&mut shutdown) => break,
            why = credentials::credential_ended(&mut ended) => {
                // The backlog is not written: nothing more may reach a peer
                // whose sign-in is gone.
                let _ = tokio::time::timeout(CLOSE_TIMEOUT, async {
                    let _ = sink.send(credential_close(why)).await;
                    let _ = sink.flush().await;
                })
                .await;
                return SocketEnd::CredentialEnded;
            }
            _ = ping.tick() => Message::Ping(Default::default()),
            event = outbox.recv() => {
                let Some(event) = event else {
                    // The hub released this socket (`PeerSender::release`) or
                    // every sender was dropped: a reconnect replaced it, it
                    // was unregistered, or the account was deleted. Nothing
                    // can reach it any more, so it closes.
                    let _ = tokio::time::timeout(CLOSE_TIMEOUT, sink.send(Message::Close(None)))
                        .await;
                    return SocketEnd::Released;
                };
                match encode_event(&event, outbox.binary_data()) {
                    Some(message) => message,
                    None => continue,
                }
            }
        };
        match write_one(&mut sink, message, &mut shutdown).await {
            Written::Done => {}
            Written::Failed => return SocketEnd::Closed,
            Written::Restarting => break,
        }
    }
    let spread = shutdown.borrow().unwrap_or_default();
    let _ = tokio::time::timeout(CLOSE_TIMEOUT, async {
        let _ = sink.send(restart_close(spread)).await;
        let _ = sink.flush().await;
    })
    .await;
    SocketEnd::Restarting
}

/// The message one queued event becomes on its socket: a `data` frame as a
/// binary message when the socket asked for them, anything else as JSON
/// (ADR-211). Whichever form the frame arrived in, each socket gets its own,
/// so an older peer on either end of a session still reads JSON.
fn encode_event(event: &RelayServerEvent, binary_data: bool) -> Option<Message> {
    if binary_data
        && let RelayServerEvent::Frame { frame } = event
        && let Some(bytes) = frame.encode_binary()
    {
        return Some(Message::Binary(bytes.into()));
    }
    serde_json::to_string(event)
        .ok()
        .map(|text| Message::Text(text.into()))
}

/// What the read side of a socket produced.
enum Inbound {
    /// A text frame.
    Text(Utf8Bytes),
    /// A binary frame: a `data` frame from a peer that reads them (ADR-211).
    Binary(Bytes),
    /// Time to refresh a daemon's `last_seen_at`.
    Heartbeat,
    /// The socket is done.
    End(SocketEnd),
}

/// The read side of one socket, with its idle deadline.
///
/// Any inbound frame (text, binary, ping, pong) proves the peer is there and
/// pushes the deadline back. The sleep timer itself is reset lazily when it
/// expires rather than on every inbound frame, avoiding per-frame timer-wheel
/// churn. Non-daemon sockets run no presence heartbeat interval at all.
struct PeerReader<St> {
    stream: St,
    writer: Option<tokio::task::JoinHandle<SocketEnd>>,
    overloaded: Arc<Notify>,
    /// Turns `Some` once the socket's sign-in ended (ADR-218).
    ended: watch::Receiver<Option<CredentialEnd>>,
    idle: std::pin::Pin<Box<tokio::time::Sleep>>,
    last_inbound: Instant,
    heartbeat: Option<tokio::time::Interval>,
    liveness: Liveness,
    last_inbound_at: DateTime<Utc>,
}

/// One step of [`PeerReader::next`], decided inside the select.
enum Step {
    Message(Option<Message>),
    Writer(SocketEnd),
    Overloaded,
    CredentialEnded,
    Idle,
    Heartbeat,
}

async fn next_heartbeat(heartbeat: &mut Option<tokio::time::Interval>) {
    match heartbeat {
        Some(interval) => {
            interval.tick().await;
        }
        None => std::future::pending().await,
    }
}

impl<St, E> PeerReader<St>
where
    St: Stream<Item = std::result::Result<Message, E>> + Unpin,
{
    fn new(
        stream: St,
        writer: tokio::task::JoinHandle<SocketEnd>,
        overloaded: Arc<Notify>,
        ended: watch::Receiver<Option<CredentialEnd>>,
        liveness: Liveness,
        emit_heartbeat: bool,
    ) -> Self {
        let now = Instant::now();
        let heartbeat = emit_heartbeat.then(|| {
            let mut interval =
                tokio::time::interval_at(now + liveness.heartbeat_every, liveness.heartbeat_every);
            interval.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
            interval
        });
        Self {
            stream,
            writer: Some(writer),
            overloaded,
            ended,
            idle: Box::pin(tokio::time::sleep_until(now + liveness.idle_timeout)),
            last_inbound: now,
            heartbeat,
            liveness,
            last_inbound_at: stored_now(),
        }
    }

    async fn next(&mut self) -> Inbound {
        loop {
            let Some(writer) = self.writer.as_mut() else {
                return Inbound::End(SocketEnd::Closed);
            };
            let step = tokio::select! {
                // A writer that ended means the hub let this socket go, the
                // relay is restarting, or the socket broke; the read side
                // stops with it instead of acting for a peer that is gone.
                end = writer => Step::Writer(end.unwrap_or(SocketEnd::Closed)),
                () = self.overloaded.notified() => Step::Overloaded,
                _ = credentials::credential_ended(&mut self.ended) => Step::CredentialEnded,
                () = &mut self.idle => Step::Idle,
                () = next_heartbeat(&mut self.heartbeat) => Step::Heartbeat,
                message = self.stream.next() => Step::Message(match message {
                    Some(Ok(message)) => Some(message),
                    Some(Err(_)) | None => None,
                }),
            };
            match step {
                Step::Writer(end) => {
                    self.writer = None;
                    return Inbound::End(end);
                }
                Step::Overloaded => return Inbound::End(SocketEnd::Overloaded),
                // The writer sends the close; the reader stops at once so no
                // further frame from this peer is acted on.
                Step::CredentialEnded => return Inbound::End(SocketEnd::CredentialEnded),
                Step::Idle => {
                    let deadline = self.last_inbound + self.liveness.idle_timeout;
                    if Instant::now() < deadline {
                        self.idle.as_mut().reset(deadline);
                        continue;
                    }
                    return Inbound::End(SocketEnd::Idle);
                }
                Step::Heartbeat => return Inbound::Heartbeat,
                Step::Message(None) => return Inbound::End(SocketEnd::Closed),
                Step::Message(Some(message)) => {
                    self.last_inbound = Instant::now();
                    self.last_inbound_at = stored_now();
                    match message {
                        Message::Text(text) => return Inbound::Text(text),
                        Message::Binary(bytes) => return Inbound::Binary(bytes),
                        Message::Close(_) => return Inbound::End(SocketEnd::Closed),
                        Message::Ping(_) | Message::Pong(_) => {}
                    }
                }
            }
        }
    }

    /// Wall-clock time of the last frame that arrived.
    fn last_inbound_at(&self) -> DateTime<Utc> {
        self.last_inbound_at
    }

    /// Waits for a writer that is closing for a restart, at most a little
    /// longer than its own bounded close, then stops it.
    async fn finish(&mut self) {
        if let Some(writer) = self.writer.as_mut() {
            let _ = tokio::time::timeout(CLOSE_TIMEOUT * 2, writer).await;
        }
        self.stop();
    }

    /// Stops the writer if it is still running.
    fn stop(&mut self) {
        if let Some(writer) = self.writer.take() {
            writer.abort();
        }
    }
}

/// Serves one authenticated relay socket until it ends, then cleans up: its
/// sessions close at their other ends and a daemon goes offline.
async fn serve_peer<Si, St, E>(
    state: AppState,
    sink: Si,
    stream: St,
    authed: Authenticated,
    announces_hello: bool,
    binary_data: bool,
    liveness: Liveness,
) -> SocketEnd
where
    Si: Sink<Message> + Unpin + Send + 'static,
    St: Stream<Item = std::result::Result<Message, E>> + Unpin,
{
    let device = authed.device.clone();
    let user_id = authed.user.id;
    let machine_id = device.machine_id;
    let kind = device.kind.clone();
    let is_daemon = kind == "daemon";
    let connection = Uuid::now_v7();

    let (tx, queues) = outbox(
        state.config.relay_queue_bytes,
        state.config.relay_queue_depth,
    );
    let queues = queues.with_binary_data(binary_data);
    let overloaded = tx.overloaded();
    let connected_at = stored_now();
    // Watched from before the socket registers, so a family revoked from
    // here on ends it (ADR-218); one revoked earlier is caught by the
    // re-check below.
    let (credential_watch, ended) = state
        .relay
        .watch_credential(connection, authed.session.family_id);
    state.relay.registration_checkpoint().await;
    // Take the device's lock before evicting the old daemon. Its final
    // offline check must see either our publication or our failed re-check,
    // even when its writer drains before the database answers us.
    let presence = if is_daemon {
        match tokio::time::timeout(RECHECK_TIMEOUT, state.relay.presence_guard(device.id)).await {
            Ok(guard) => Some(guard),
            Err(_) => {
                tracing::warn!(device_id = %device.id, "timed out waiting to register a daemon");
                return SocketEnd::Released;
            }
        }
    } else {
        None
    };
    let generation = state
        .relay
        .register(Peer {
            device_id: device.id,
            connection_id: connection,
            announces_hello,
            user_id,
            machine_id,
            kind: kind.clone(),
            tx,
            connected_at,
        })
        .await;
    let writer = tokio::spawn(write_loop(
        sink,
        queues,
        liveness.ping_every,
        state.relay.shutdown_signal(),
        ended.clone(),
    ));

    // The credential was checked before the upgrade. A revocation or sign-out
    // that committed since then may have run its disconnect before this
    // socket was registered, so read it again now that the socket is
    // reachable (ADR-127): either that disconnect saw this socket, or it ran
    // after the commit this read sees.
    let checked = tokio::time::timeout(
        RECHECK_TIMEOUT,
        credential_still_live(&state, device.id, authed.session.id),
    )
    .await;
    if !matches!(checked, Ok(true)) {
        let closed = state.relay.unregister(device.id, connection).await;
        drop(presence);
        state
            .relay
            .close_partners(connection, closed.sessions)
            .await;
        // Its queue is released, so the writer sends a close and ends.
        let _ = tokio::time::timeout(CLOSE_TIMEOUT * 2, writer).await;
        drop(credential_watch);
        tracing::info!(device_id = %device.id, timed_out = checked.is_err(), "closed a relay socket whose credential could not be confirmed");
        return SocketEnd::Released;
    }

    // Serialize `touch_device` and `relay.opened` audit writes onto one bounded
    // per-socket writer task so pipelined `Open` + `Data(Noise msg1)` never
    // blocks on a synchronous DB write, DB load stays bounded, and every
    // `relay.opened` commits strictly before socket disconnect (ADR-178).
    let (log_tx, log_writer) = spawn_relay_log_writer(
        state.store.clone(),
        Arc::clone(&state.relay),
        user_id,
        device.id,
        generation,
    );
    let _ = log_tx.try_send(RelayLogOp::TouchDevice(device.id));
    let mut work = SocketWork::new(&authed, log_tx);
    let mut publication = None;
    if let Some(_presence) = presence {
        // An explicit disconnect may have removed us during the re-check.
        if state.relay.owns_presence(device.id, generation).await {
            publication = Some(state.relay.publish_online(device.id, generation));
            let _ = state
                .store
                .set_presence(device.id, user_id, machine_id, true, connected_at)
                .await;
            if let Some(machine_id) = machine_id {
                // A build that predates hellos cannot say it admits account
                // devices (ADR-097); a current one says so in its hello, and
                // a change sends it a fresh snapshot then.
                if !announces_hello
                    && let Err(error) = state
                        .store
                        .record_hello(user_id, device.id, machine_id, false)
                        .await
                {
                    tracing::warn!(%machine_id, %error, "could not record a daemon's account-link support");
                }
                crate::api::publish_devices(
                    &state.store,
                    &state.relay,
                    machine_id,
                    crate::api::DeviceAudience::Connection(connection),
                    None,
                )
                .await;
                state
                    .relay
                    .broadcast_presence(
                        user_id,
                        crate::store::presence_update(
                            machine_id,
                            true,
                            Some(Utc::now()),
                            Some(connected_at),
                            Some(connected_at),
                        ),
                    )
                    .await;
            }
            // No frame has been read yet. Only TouchDevice precedes this
            // audit, so it always has a slot, even on a blocked database.
            let connected = RelayLogOp::Audit {
                user_id: Some(user_id),
                device_id: Some(device.id),
                event: "relay.connected",
                target_kind: Some("device"),
                target_id: Some(device.id.to_string()),
                details: connection_details(connection, machine_id, connected_at, None),
            };
            if work.log_tx.send(connected).await.is_err() {
                tracing::warn!(%user_id, "relay log writer stopped before the connected audit");
            }
        }
    }

    // The idle clock starts here, after the start-up writes above, so a slow
    // database cannot eat into a peer's 45 s.
    let mut reader = PeerReader::new(stream, writer, overloaded, ended, liveness, is_daemon);
    let end = loop {
        match reader.next().await {
            Inbound::Text(text) => {
                handle_text(&state, &authed, connection, &mut work, text.as_str()).await
            }
            Inbound::Binary(bytes) => {
                handle_binary(&state, &authed, connection, &mut work, &bytes).await
            }
            Inbound::Heartbeat => {
                // Queued, never awaited: a slow database must not hold up
                // this socket's sessions.
                if is_daemon && state.relay.owns_presence(device.id, generation).await {
                    state.relay.queue_heartbeat(
                        &state.store,
                        device.id,
                        connection,
                        reader.last_inbound_at(),
                    );
                }
            }
            Inbound::End(end) => break end,
        }
    };
    let disconnected_at = stored_now();
    let last_seen_at = reader.last_inbound_at();
    drop(credential_watch);
    if state.relay.shutting_down() || end == SocketEnd::CredentialEnded {
        // The writer owes this socket its 1012, or its credential close: let
        // it finish that bounded close instead of aborting it mid-send.
        reader.finish().await;
    } else {
        reader.stop();
    }
    match end {
        SocketEnd::Idle => tracing::info!(
            device_id = %device.id,
            kind = %kind,
            silent_secs = liveness.idle_timeout.as_secs(),
            "relay dropped a silent socket"
        ),
        SocketEnd::Overloaded => tracing::info!(
            device_id = %device.id,
            kind = %kind,
            "relay dropped a socket that stopped reading"
        ),
        SocketEnd::Restarting => {
            tracing::debug!(device_id = %device.id, "relay socket closed for restart")
        }
        SocketEnd::CredentialEnded => tracing::info!(
            device_id = %device.id,
            kind = %kind,
            "relay closed a socket whose sign-in ended"
        ),
        SocketEnd::Closed | SocketEnd::Released => {}
    }

    // Opens still being authorised stop before the socket's sessions are
    // removed, so none can register a session for a socket that is gone.
    work.opens.shutdown().await;
    if let Some(key) = &work.activity_key {
        // A daemon's frames already read are still alerted, by its computer's
        // one activity task, unless its sign-in ended or the hub let the
        // device go (removed, account deleted): then what this socket left
        // waiting is dropped.
        let gone = end == SocketEnd::Released && !state.relay.online(device.id).await;
        if end == SocketEnd::CredentialEnded || gone {
            state.relay.activity.discard(key, connection);
        }
    }

    // Stop routing sessions immediately. The last publisher still owes
    // an offline update if a replacement fails its credential check.
    if is_daemon {
        state.relay.forget_heartbeat(device.id, connection);
    }
    let (closed, draining) = state.relay.unregister_for_drain(device.id, connection);
    // Discard pending capability changes from a sign-in that ended.
    let draining = draining.filter(|_| end != SocketEnd::CredentialEnded);
    state
        .relay
        .close_partners(connection, closed.sessions)
        .await;
    // Drain queued device, hello and connected/opened writes before returning
    // or recording `relay.disconnected`, preserving audit order.
    drop(work);
    let _ = log_writer.await;
    drop(draining);
    let Some(_publication) = publication else {
        return end;
    };
    // A replacement can publish while this writer drains, or register and
    // leave without publishing anything. Serialize this check with its write.
    let _presence = state.relay.presence_guard(device.id).await;
    if !state.relay.may_publish_offline(device.id, generation).await {
        return end;
    }
    let _ = state
        .store
        .set_presence(device.id, user_id, machine_id, false, last_seen_at)
        .await;
    // A restarting relay is closing every socket, the owner's included; the
    // daemon reconnects within seconds, so it publishes no offline flicker.
    if let Some(machine_id) = machine_id
        && end != SocketEnd::Restarting
    {
        state
            .relay
            .broadcast_presence(
                user_id,
                crate::store::presence_update(
                    machine_id,
                    false,
                    Some(last_seen_at),
                    Some(last_seen_at),
                    None,
                ),
            )
            .await;
    }
    state
        .store
        .audit(
            Some(user_id),
            Some(device.id),
            "relay.disconnected",
            Some("device"),
            Some(&device.id.to_string()),
            connection_details(connection, machine_id, disconnected_at, Some(end)),
        )
        .await
        .ok();
    end
}

/// Audit rows from different socket writers may commit out of order.
/// Carry the event time and socket id independently of the database clock.
fn connection_details(
    connection: Uuid,
    machine: Option<Uuid>,
    at: DateTime<Utc>,
    end: Option<SocketEnd>,
) -> serde_json::Value {
    let mut details = serde_json::json!({
        "machine_id": machine,
        "connection_id": connection,
        "event_at": at,
    });
    if let Some(reason) = end {
        details["reason"] = reason.as_str().into();
    } else {
        details["kind"] = "daemon".into();
    }
    details
}

/// Bounded per-socket background DB write queue for relay metadata.
const RELAY_LOG_QUEUE_CAPACITY: usize = 64;

enum RelayLogOp {
    TouchDevice(Uuid),
    /// Records whether a daemon's hello offered account links (ADR-097),
    /// written here rather than in the read loop (ADR-218).
    AccountLinks {
        machine_id: Uuid,
        enabled: bool,
    },
    Audit {
        user_id: Option<Uuid>,
        device_id: Option<Uuid>,
        event: &'static str,
        target_kind: Option<&'static str>,
        target_id: Option<String>,
        details: serde_json::Value,
    },
}

fn spawn_relay_log_writer(
    store: crate::store::Store,
    relay: Arc<RelayHub>,
    user: Uuid,
    device: Uuid,
    generation: u64,
) -> (mpsc::Sender<RelayLogOp>, tokio::task::JoinHandle<()>) {
    let (tx, mut rx) = mpsc::channel::<RelayLogOp>(RELAY_LOG_QUEUE_CAPACITY);
    let handle = tokio::spawn(async move {
        while let Some(op) = rx.recv().await {
            match op {
                RelayLogOp::TouchDevice(device_id) => {
                    let _ = store.touch_device(device_id).await;
                }
                RelayLogOp::AccountLinks {
                    machine_id,
                    enabled,
                } => {
                    // A queued hello cannot overwrite a replacement's
                    // capability, including a pre-hello downgrade.
                    let _guard = relay.presence_guard(device).await;
                    if relay.owns_presence(device, generation).await
                        && let Err(error) =
                            store.record_hello(user, device, machine_id, enabled).await
                    {
                        tracing::warn!(%machine_id, %error, "could not record a daemon's account-link support");
                    }
                }
                RelayLogOp::Audit {
                    user_id,
                    device_id,
                    event,
                    target_kind,
                    target_id,
                    details,
                } => {
                    let _ = store
                        .audit(
                            user_id,
                            device_id,
                            event,
                            target_kind,
                            target_id.as_deref(),
                            details,
                        )
                        .await;
                }
            }
        }
    });
    (tx, handle)
}

/// Opens one socket may have waiting for authorisation at once; past it an
/// open is refused as backpressure, like a daemon past its open allowance.
pub const MAX_PENDING_OPENS: usize = 32;

/// Bytes of data one opening session may hold while its open is authorised,
/// counted as the outbox counts them; past it a data frame is dropped like
/// one for a slow peer (the Noise layer retransmits).
pub const PENDING_OPEN_BYTES: usize = 256 * 1024;

/// Bytes of data all of one socket's opening sessions may hold together;
/// past it a data frame is dropped the same way.
pub const PENDING_SOCKET_BYTES: usize = 1024 * 1024;

/// The largest open payload the relay reads. A `RelayOpen` is a machine id
/// and a service name, about 100 bytes.
pub const OPEN_PAYLOAD_BYTES: usize = 4 * 1024;

/// The largest hello payload the relay reads: a short list of feature names.
pub const HELLO_PAYLOAD_BYTES: usize = 16 * 1024;

/// How long an open waits for one of the relay's open authorisations
/// ([`RelayHub::open_authorisations`]) before it is refused as backpressure.
pub const OPEN_PERMIT_WAIT: Duration = Duration::from_secs(10);

/// Opens authorised at once relay-wide when no pool size is given: half the
/// default pool of 16.
pub const DEFAULT_OPEN_AUTHORISATIONS: usize = 8;

/// What an open's authorisation needs from its frame, once validated. The
/// frame itself is not kept: the open forwarded to the daemon is rebuilt from
/// these (ADR-218).
#[derive(Clone, Copy, Debug)]
struct OpenRequest {
    machine_id: Uuid,
    service: RelayService,
}

/// One open of a `conn_id` and what the peer sent for it meanwhile.
#[derive(Debug)]
struct Opening {
    request: OpenRequest,
    frames: Vec<RelayFrame>,
    bytes: usize,
    /// The peer closed the session before its open was answered. Kept as a
    /// flag, so repeated closes hold nothing more, and data after it is
    /// dropped.
    close: bool,
}

impl Opening {
    fn new(request: OpenRequest) -> Self {
        Self {
            request,
            frames: Vec::new(),
            bytes: 0,
            close: false,
        }
    }
}

/// A `conn_id` whose open is being authorised.
///
/// A peer may close a session and open the same `conn_id` again before the
/// first open was answered (ADR-089 lets a closed id be reused). That second
/// open waits here, with its own frames, and is authorised once the first one
/// and its close went through, so the daemon sees them in the order sent. One
/// such successor is kept; a third open while both wait is refused.
#[derive(Debug)]
struct PendingOpen {
    current: Opening,
    next: Option<Opening>,
}

/// Opens being authorised on one socket, by conn_id, and the bytes their
/// held frames take together.
#[derive(Debug, Default)]
struct Pending {
    opens: HashMap<String, PendingOpen>,
    bytes: usize,
}

impl Pending {
    /// Ends `conn_id`'s current open, dropping what it still held: its
    /// successor takes its place, or the entry goes. Returns the successor's
    /// request.
    fn advance(&mut self, conn_id: &str) -> Option<OpenRequest> {
        let entry = self.opens.get_mut(conn_id)?;
        self.bytes -= entry.current.bytes;
        match entry.next.take() {
            Some(next) => {
                let request = next.request;
                entry.current = next;
                Some(request)
            }
            None => {
                self.opens.remove(conn_id);
                None
            }
        }
    }
}

/// Opens being authorised on one socket.
type PendingOpens = Arc<std::sync::Mutex<Pending>>;

fn pending_opens(pending: &PendingOpens) -> std::sync::MutexGuard<'_, Pending> {
    pending
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

/// Work a socket's read loop hands off so it never waits on the database
/// (ADR-218): its audit writes, a daemon's activity frames, and opens being
/// authorised.
///
/// One `Open` used to be authorised inside the read loop, so a phone's open
/// to one computer waited on Postgres while its traffic to every other
/// computer stalled behind it. Now each open is authorised in its own task.
/// Data and close frames the peer pipelines behind an open (the first Noise
/// message follows its open at once) are held for that `conn_id` and routed,
/// in order, once the session is registered, so ordering within a session is
/// what it was. Frames of other sessions route at once.
struct SocketWork {
    log_tx: mpsc::Sender<RelayLogOp>,
    /// A daemon's key in [`RelayHub::activity`]: its computer, or the device
    /// itself when it has none.
    activity_key: Option<String>,
    pending: PendingOpens,
    opens: tokio::task::JoinSet<()>,
}

/// Who is opening a session, as the open's authorisation needs it.
#[derive(Clone, Copy, Debug)]
struct Opener {
    user_id: Uuid,
    device_id: Uuid,
    is_daemon: bool,
    own_machine: Option<Uuid>,
}

/// What became of an open handed to [`SocketWork::begin_open`].
#[derive(Debug, PartialEq, Eq)]
enum Begun {
    /// A task authorises it.
    Started,
    /// It waits behind an earlier open of the same `conn_id`.
    Queued,
}

impl SocketWork {
    fn new(authed: &Authenticated, log_tx: mpsc::Sender<RelayLogOp>) -> Self {
        let activity_key = (authed.device.kind == "daemon").then(|| {
            authed
                .device
                .machine_id
                .unwrap_or(authed.device.id)
                .to_string()
        });
        Self {
            log_tx,
            activity_key,
            pending: PendingOpens::default(),
            opens: tokio::task::JoinSet::new(),
        }
    }

    /// Records an open of `conn_id` as pending, or refuses it. Never waits.
    fn begin_open(&self, relay: &RelayHub, conn_id: &str, request: OpenRequest) -> Result<Begun> {
        let mut pending = pending_opens(&self.pending);
        if let Some(entry) = pending.opens.get_mut(conn_id) {
            // The same id again, after the peer closed the open still being
            // authorised: it goes next, in order (ADR-089).
            if entry.next.is_none() && entry.current.close {
                entry.next = Some(Opening::new(request));
                return Ok(Begun::Queued);
            }
            return Err(AppError::conflict(
                "conn_id_in_use",
                "a session with this conn_id is already opening",
            ));
        }
        // A conn_id already in use is refused at once, before frames of that
        // live session could be held for an open that must fail.
        if relay.has_session(conn_id) {
            return Err(AppError::conflict(
                "conn_id_in_use",
                "a session with this conn_id already exists",
            ));
        }
        if pending.opens.len() >= MAX_PENDING_OPENS {
            return Err(AppError::unavailable(
                "relay_backpressure",
                "too many sessions are opening on this connection; try again",
            ));
        }
        pending.opens.insert(
            conn_id.to_owned(),
            PendingOpen {
                current: Opening::new(request),
                next: None,
            },
        );
        Ok(Begun::Started)
    }

    /// Holds a data or close frame whose session is still opening. Returns
    /// the frame when its session is not opening, for routing now.
    fn hold_if_opening(&self, frame: RelayFrame) -> Option<RelayFrame> {
        let mut guard = pending_opens(&self.pending);
        let pending = &mut *guard;
        let Some(entry) = pending.opens.get_mut(&frame.conn_id) else {
            return Some(frame);
        };
        let opening = entry.next.as_mut().unwrap_or(&mut entry.current);
        if frame.kind == RelayFrameKind::Close {
            opening.close = true;
            return None;
        }
        let cost = frame_cost(&frame);
        // Data after the session's own close would have found no session.
        if !opening.close
            && opening.bytes + cost <= PENDING_OPEN_BYTES
            && pending.bytes + cost <= PENDING_SOCKET_BYTES
        {
            opening.bytes += cost;
            pending.bytes += cost;
            opening.frames.push(frame);
        } else {
            tracing::debug!(conn_id = %frame.conn_id, "relay dropped a data frame for a session still opening");
        }
        None
    }
}

/// Turns one computer's activity frames into alerts, off its sockets' read
/// loops and under the per-computer cap (ADR-218), until its queue is empty.
/// At most one runs per computer, whichever of its sockets sent the frames.
async fn run_activity(state: AppState, key: String, queue: Arc<activity::ActivityQueue>) {
    let limit = state.config.rate_limits.activity_per_minute;
    let limited_state = state.clone();
    let limited_key = key.clone();
    activity::drain(
        &state.relay.activity,
        &key,
        queue,
        &state.rate,
        limit,
        |retry, connection| {
            let state = limited_state.clone();
            let key = limited_key.clone();
            async move {
                tracing::warn!(
                    computer = %key,
                    limit,
                    retry_secs = retry.as_secs(),
                    "a daemon sent more activity than the relay alerts per minute; keeping each thread's latest"
                );
                if let Some(connection) = connection {
                    state
                        .relay
                        .send_error_to(
                            connection,
                            None,
                            "activity_rate_limited",
                            "this computer sent more thread activity than the relay alerts on per minute; each thread's latest state is sent when the minute is up",
                        )
                        .await;
                }
            }
        },
        |waiting| {
            let state = state.clone();
            async move {
                let activity::Waiting {
                    activity,
                    user_id,
                    machine_id,
                    connection,
                } = waiting;
                // An alert names a thread, not a host, so Connect can only tie
                // it to the daemon's machine: a machine whose main host is
                // switched off wakes no phone. The daemon itself drops alerts
                // for threads on a switched-off WSL distribution (ADR-057).
                let muted = match machine_id {
                    Some(machine_id) => match state.store.machine_enabled(machine_id).await {
                        Ok(enabled) => !enabled,
                        Err(error) => {
                            tracing::warn!(%machine_id, %error, "could not read whether a machine is switched on; activity dropped");
                            state
                                .relay
                                .send_error_to(
                                    connection,
                                    None,
                                    &error.body().code,
                                    &error.body().message,
                                )
                                .await;
                            return;
                        }
                    },
                    None => false,
                };
                if !muted {
                    // The machine comes from the daemon's own link, so the
                    // tap opens the thread on the computer that sent it
                    // (ADR-221).
                    state.alerts.ingest_from(user_id, machine_id, activity).await;
                }
            }
        },
    )
    .await;
}

/// One open handed to the socket's task set.
struct OpenJob {
    opener: Opener,
    conn_id: String,
    request: OpenRequest,
    connection: Uuid,
    log_tx: mpsc::Sender<RelayLogOp>,
    pending: PendingOpens,
}

/// Authorises one open and registers its session, then routes the frames the
/// peer sent for it meanwhile; then does the same for an open of the same
/// `conn_id` that waited behind it. Runs in the socket's own task set.
async fn finish_open(state: AppState, job: OpenJob) {
    let OpenJob {
        opener,
        conn_id,
        mut request,
        connection,
        log_tx,
        pending,
    } = job;
    loop {
        let open = open_session(&state, opener, &conn_id, request, connection);
        let next = match audit_open(&log_tx, opener, &conn_id, request, open).await {
            Ok(()) => route_held(&state, connection, &conn_id, &pending).await,
            Err(error) => {
                // What was held for a refused open goes with it.
                let next = pending_opens(&pending).advance(&conn_id);
                state
                    .relay
                    .send_error_to(
                        connection,
                        Some(conn_id.clone()),
                        &error.body().code,
                        &error.body().message,
                    )
                    .await;
                next
            }
        };
        match next {
            Some(next) => request = next,
            None => return,
        }
    }
}

/// Routes what arrived for a session while it opened, in order, then its
/// close if the peer sent one. A frame that arrives during this loop is held
/// behind them; once nothing is held the entry goes and later frames route
/// directly, after these. Returns the request of an open of the same
/// `conn_id` that waited behind the close.
async fn route_held(
    state: &AppState,
    connection: Uuid,
    conn_id: &str,
    pending: &PendingOpens,
) -> Option<OpenRequest> {
    loop {
        let (frames, close) = {
            let mut guard = pending_opens(pending);
            let pending = &mut *guard;
            let entry = pending.opens.get_mut(conn_id)?;
            let opening = &mut entry.current;
            if opening.frames.is_empty() && !opening.close {
                // Nothing waits behind an open that was not closed.
                pending.opens.remove(conn_id);
                return None;
            }
            pending.bytes -= opening.bytes;
            opening.bytes = 0;
            (std::mem::take(&mut opening.frames), opening.close)
        };
        for frame in frames {
            route_or_answer(state, connection, frame).await;
        }
        if close {
            route_or_answer(state, connection, RelayFrame::close(conn_id)).await;
            // Anything after the close had no session; an open of the same
            // id sent after it goes next.
            return pending_opens(pending).advance(conn_id);
        }
    }
}

/// Routes one data or close frame; only a missing, foreign or ended session
/// is answered. A frame dropped for a slow peer is not an error.
async fn route_or_answer(state: &AppState, connection: Uuid, frame: RelayFrame) {
    if let Err((conn_id, error)) = state.relay.route_frame(connection, frame).await {
        state
            .relay
            .send_error_to(
                connection,
                Some(conn_id),
                &error.body().code,
                &error.body().message,
            )
            .await;
    }
}

/// Handles one text frame from a socket.
///
/// A refused `open` is answered under its own `conn_id` (ADR-089): the client
/// fails that relay path at once instead of waiting out its open timeout.
async fn handle_text(
    state: &AppState,
    authed: &Authenticated,
    connection: Uuid,
    work: &mut SocketWork,
    text: &str,
) {
    let Ok(frame) = serde_json::from_str::<RelayFrame>(text) else {
        state
            .relay
            .send_error_to(
                connection,
                None,
                "invalid_frame",
                "relay frames must be JSON",
            )
            .await;
        return;
    };
    handle_frame(state, authed, connection, work, frame).await;
}

/// A binary message: one `data` frame in its binary form (ADR-211). It goes
/// through the same checks and routing as the JSON form; a peer that sends
/// anything else in binary is told so, unechoed.
async fn handle_binary(
    state: &AppState,
    authed: &Authenticated,
    connection: Uuid,
    work: &mut SocketWork,
    bytes: &[u8],
) {
    match RelayFrame::decode_binary(bytes) {
        Ok(frame) => handle_frame(state, authed, connection, work, frame).await,
        Err(error) => {
            state
                .relay
                .send_error_to(connection, None, "invalid_frame", error.as_str())
                .await;
        }
    }
}

async fn handle_frame(
    state: &AppState,
    authed: &Authenticated,
    connection: Uuid,
    work: &mut SocketWork,
    frame: RelayFrame,
) {
    // Every queue that keeps a conn_id (pending closes, opens) is sized for
    // short ids; a long one is refused here, unechoed, for every frame kind.
    if frame.conn_id.len() > outbox::MAX_CONN_ID_BYTES {
        state
            .relay
            .send_error_to(
                connection,
                None,
                "conn_id_too_long",
                "a conn_id may be at most 128 bytes",
            )
            .await;
        return;
    }
    let scope = (frame.kind == RelayFrameKind::Open).then(|| frame.conn_id.clone());
    if frame.payload.len() > state.config.relay_max_frame_bytes {
        state
            .relay
            .send_error_to(
                connection,
                scope,
                "frame_too_large",
                "the frame payload is larger than this relay accepts",
            )
            .await;
        return;
    }
    if let Err(error) = dispatch(state, authed, frame, connection, work).await {
        state
            .relay
            .send_error_to(connection, scope, &error.body().code, &error.body().message)
            .await;
    }
}

/// Reads one activity frame, or decides it must publish nothing.
///
/// Only a machine's daemon observes a thread, so a phone or desktop frame is
/// ignored rather than turned into an alert for an account it may share. A
/// daemon's payload must be the fixed [`rein_protocol::AgentActivity`] shape;
/// anything else is a bad request, not a partial alert.
fn activity_payload(
    device_kind: &str,
    payload: &[u8],
) -> Result<Option<rein_protocol::AgentActivity>> {
    if device_kind != "daemon" {
        return Ok(None);
    }
    // Bounded before it is parsed, and again after, so what waits for the
    // database is small whatever was sent (ADR-218).
    activity::payload_fits(payload).map_err(|_| {
        AppError::bad_request(
            "activity_too_large",
            "the activity payload is larger than the relay accepts",
        )
    })?;
    let activity = serde_json::from_slice(payload).map_err(|_| {
        AppError::bad_request(
            "activity_invalid",
            "the activity payload must be AgentActivity JSON",
        )
    })?;
    activity::bounded(activity).map(Some).map_err(|_| {
        AppError::bad_request(
            "activity_invalid",
            "an activity's thread and transition ids may be at most 128 bytes",
        )
    })
}

async fn dispatch(
    state: &AppState,
    authed: &Authenticated,
    frame: RelayFrame,
    connection: Uuid,
    work: &mut SocketWork,
) -> Result<()> {
    match frame.kind {
        RelayFrameKind::Ping => {
            state
                .relay
                .send_to(
                    connection,
                    RelayServerEvent::Frame {
                        frame: RelayFrame {
                            conn_id: frame.conn_id,
                            kind: RelayFrameKind::Ping,
                            payload: frame.payload,
                        },
                    },
                )
                .await
        }
        RelayFrameKind::Open => {
            // Read only when small: the open is about 100 bytes.
            if frame.payload.len() > OPEN_PAYLOAD_BYTES {
                return Err(AppError::bad_request(
                    "open_invalid",
                    "the open payload is larger than a RelayOpen",
                ));
            }
            let open: RelayOpen = serde_json::from_slice(&frame.payload).map_err(|_| {
                AppError::bad_request("open_invalid", "the open payload must be RelayOpen JSON")
            })?;
            let machine_id = Uuid::parse_str(&open.machine_id).map_err(|_| {
                AppError::bad_request("machine_invalid", "machine_id is not a UUID")
            })?;
            let is_daemon = authed.device.kind == "daemon";
            match (is_daemon, open.service) {
                (true, RelayService::Secure) => {
                    return Err(AppError::forbidden(
                        "open_forbidden",
                        "a daemon may only open a peer MCP relay session",
                    ));
                }
                (false, RelayService::SecureMcp) => {
                    // `/secure-mcp` admits peer daemon keys only. Letting a
                    // user device open it would still fail its handshake, but
                    // rejecting the route here keeps the relay's guarantees
                    // explicit.
                    return Err(AppError::forbidden(
                        "open_forbidden",
                        "only a daemon may open the peer MCP relay service",
                    ));
                }
                _ => {}
            }
            // The database work runs in the socket's own task set, never in
            // this read loop (ADR-218); the result is answered under the
            // open's conn_id either way. Only the validated fields are kept.
            let request = OpenRequest {
                machine_id,
                service: open.service,
            };
            if work.begin_open(&state.relay, &frame.conn_id, request)? == Begun::Queued {
                return Ok(());
            }
            while work.opens.try_join_next().is_some() {}
            let opener = Opener {
                user_id: authed.user.id,
                device_id: authed.device.id,
                is_daemon,
                own_machine: if is_daemon {
                    authed.device.machine_id
                } else {
                    None
                },
            };
            work.opens.spawn(finish_open(
                state.clone(),
                OpenJob {
                    opener,
                    conn_id: frame.conn_id,
                    request,
                    connection,
                    log_tx: work.log_tx.clone(),
                    pending: Arc::clone(&work.pending),
                },
            ));
            Ok(())
        }
        RelayFrameKind::Data | RelayFrameKind::Close => {
            // A frame for a session whose open is still being authorised
            // waits for it, in order.
            if let Some(frame) = work.hold_if_opening(frame) {
                route_or_answer(state, connection, frame).await;
            }
            Ok(())
        }
        RelayFrameKind::Activity => {
            // Only the machine's daemon observes a thread, and only a daemon
            // may wake a phone. A client device's frame is ignored rather than
            // treated as an alert for an account it may share. The database
            // work and the per-computer cap run off this loop, in the
            // computer's one activity task (ADR-218).
            if let Some(activity) = activity_payload(&authed.device.kind, &frame.payload)?
                && let Some(key) = &work.activity_key
            {
                let waiting = activity::Waiting {
                    activity,
                    user_id: authed.user.id,
                    machine_id: authed.device.machine_id,
                    connection,
                };
                if let Some(queue) = state.relay.activity.push(key, waiting) {
                    tokio::spawn(run_activity(state.clone(), key.clone(), queue));
                }
            }
            Ok(())
        }
        RelayFrameKind::GuestHttp => {
            // Only a daemon answers a guest exchange; a client device has no
            // waiting request and its frame is ignored. The waiter is bound to
            // this device id, so another daemon cannot answer it either.
            if authed.device.kind != "daemon" {
                return Ok(());
            }
            if let Ok(response) =
                serde_json::from_slice::<rein_protocol::GuestHttpResponse>(&frame.payload)
            {
                state
                    .relay
                    .complete_guest(
                        DaemonLink {
                            device_id: authed.device.id,
                            connection_id: connection,
                        },
                        response,
                    )
                    .await;
            }
            Ok(())
        }
        RelayFrameKind::GuestHttpAdmit => {
            // Only a daemon admits an upload, and only for the exchange it was
            // asked to handle.
            if authed.device.kind != "daemon" {
                return Ok(());
            }
            if let Ok(admission) =
                serde_json::from_slice::<rein_protocol::GuestHttpAdmission>(&frame.payload)
            {
                state
                    .relay
                    .admit_guest(
                        DaemonLink {
                            device_id: authed.device.id,
                            connection_id: connection,
                        },
                        &admission.request_id,
                    )
                    .await;
            }
            Ok(())
        }
        RelayFrameKind::GuestHttpChunk => {
            if authed.device.kind != "daemon" {
                return Ok(());
            }
            if let Ok(chunk) =
                serde_json::from_slice::<rein_protocol::GuestHttpChunk>(&frame.payload)
            {
                state
                    .relay
                    .complete_guest_chunk(
                        DaemonLink {
                            device_id: authed.device.id,
                            connection_id: connection,
                        },
                        chunk,
                    )
                    .await;
            }
            Ok(())
        }
        RelayFrameKind::Hello => {
            // A hello tells the relay which guest protocol the peer speaks.
            // Only a daemon uses it; a client has no guest exchange to offer.
            if authed.device.kind != "daemon" {
                return Ok(());
            }
            // Its features are kept while the socket lives: a short list.
            if frame.payload.len() > HELLO_PAYLOAD_BYTES {
                return Err(AppError::bad_request(
                    "hello_too_large",
                    "the hello payload is larger than the relay accepts",
                ));
            }
            if let Ok(hello) = serde_json::from_slice::<rein_protocol::RelayHello>(&frame.payload) {
                let account_links = hello
                    .features
                    .iter()
                    .any(|feature| feature == rein_protocol::RELAY_FEATURE_ACCOUNT_LINKS);
                let live = state
                    .relay
                    .announce(authed.device.id, connection, hello)
                    .await;
                // Kept per machine, so it holds while the daemon is offline. A
                // change links or unlinks the account's devices and sends the
                // daemon a fresh snapshot (ADR-097). Written in order by the
                // socket's own writer, so this loop never waits on the query;
                // it waits only if that bounded queue is full (ADR-218).
                if live && let Some(machine_id) = authed.device.machine_id {
                    let _ = work
                        .log_tx
                        .send(RelayLogOp::AccountLinks {
                            machine_id,
                            enabled: account_links,
                        })
                        .await;
                }
            }
            Ok(())
        }
        RelayFrameKind::GuestHttpCancel => {
            // Only the relay sends this, to a daemon whose admission it gave
            // up on. A device sending one is ignored: it has no slot here.
            Ok(())
        }
    }
}

/// Authorises one open against the database and registers its session.
/// Answered under the open's conn_id by the caller (ADR-089).
async fn open_session(
    state: &AppState,
    opener: Opener,
    conn_id: &str,
    request: OpenRequest,
    connection: Uuid,
) -> Result<()> {
    let OpenRequest {
        machine_id,
        service,
    } = request;
    let is_daemon = opener.is_daemon;
    // Relay-wide, at most a share of the database pool authorises opens at
    // once, so one socket's 32 pending opens cannot take every connection
    // (ADR-218).
    let auth = {
        let _permit =
            tokio::time::timeout(OPEN_PERMIT_WAIT, state.relay.open_authorisations.acquire())
                .await
                .ok()
                .and_then(std::result::Result::ok)
                .ok_or_else(|| {
                    AppError::unavailable(
                        "relay_backpressure",
                        "the relay is opening too many sessions; try again",
                    )
                })?;
        state
            .store
            .authorize_relay_open(
                opener.user_id,
                opener.device_id,
                machine_id,
                opener.own_machine,
            )
            .await?
    };
    if is_daemon {
        // Cross-machine sharing is between two machines of the same
        // account. The owner's `/secure-mcp` still authorises the
        // caller by its registered peer key, so this relay check only
        // narrows who may ask.
        if auth.user_id != opener.user_id {
            return Err(AppError::forbidden(
                "machine_forbidden",
                "the machine belongs to another account",
            ));
        }
        if opener.own_machine == Some(machine_id) {
            return Err(AppError::forbidden(
                "machine_forbidden",
                "a daemon may not open a peer session to its own machine",
            ));
        }
    } else if !auth.device_allowed {
        return Err(AppError::forbidden(
            "machine_forbidden",
            "this device is not paired with the machine",
        ));
    }
    // A switched-off machine takes no sessions, from a person's device
    // or a peer daemon, and a switched-off daemon opens none (ADR-057).
    // Checked after ownership, so another account learns nothing.
    if !auth.target_enabled {
        return Err(AppError::forbidden_hint(
            "host_disabled",
            "the machine's host is switched off",
            "Turn the host back on in Settings → Hosts.",
        ));
    }
    if is_daemon && !auth.own_enabled {
        return Err(AppError::forbidden(
            "host_disabled",
            "this machine's host is switched off",
        ));
    }
    let daemon_device_id = auth
        .daemon_device_id
        .ok_or_else(|| AppError::unavailable("daemon_missing", "the machine has no daemon"))?;
    // Answered under the open's conn_id by the caller, so the client
    // fails this relay path at once (ADR-089).
    let Some(daemon_link) = state.relay.link(daemon_device_id).await else {
        return Err(AppError::unavailable(
            "daemon_offline",
            "the machine's daemon is not connected",
        ));
    };

    let forwarded = RelayOpen {
        machine_id: machine_id.to_string(),
        device_id: Some(opener.device_id.to_string()),
        service,
    };
    let frame = RelayFrame {
        conn_id: conn_id.to_owned(),
        kind: RelayFrameKind::Open,
        payload: serde_json::to_vec(&forwarded)
            .map_err(|_| AppError::internal("serialise RelayOpen"))?,
    };
    state
        .relay
        .open(
            Session {
                conn_id: conn_id.to_owned(),
                client_device_id: opener.device_id,
                daemon_device_id,
                machine_id,
                user_id: opener.user_id,
                client_connection: connection,
                daemon_connection: daemon_link.connection_id,
            },
            frame,
        )
        .await
}

/// Reserve before authorisation so a full queue cannot leave an already
/// authorised open waiting across a revocation. Once the session is visible
/// there is no cancellation point before the audit reaches the writer.
async fn audit_open(
    log_tx: &mpsc::Sender<RelayLogOp>,
    opener: Opener,
    conn_id: &str,
    request: OpenRequest,
    open: impl std::future::Future<Output = Result<()>>,
) -> Result<()> {
    let permit = log_tx.reserve().await.map_err(|_| {
        AppError::unavailable("relay_backpressure", "the relay audit writer stopped")
    })?;
    open.await?;
    permit.send(RelayLogOp::Audit {
        user_id: Some(opener.user_id),
        device_id: Some(opener.device_id),
        event: "relay.opened",
        target_kind: Some("machine"),
        target_id: Some(request.machine_id.to_string()),
        details: serde_json::json!({
            "conn_id": conn_id,
            "service": request.service.as_str(),
        }),
    });
    Ok(())
}

fn bearer(headers: &HeaderMap) -> Option<String> {
    headers
        .get(axum::http::header::AUTHORIZATION)
        .and_then(|value| value.to_str().ok())
        .and_then(|value| value.strip_prefix("Bearer "))
        .map(ToOwned::to_owned)
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;

    use sqlx::postgres::PgPoolOptions;

    use super::*;
    use crate::alerts::AlertService;
    use crate::config::Config;
    use crate::crypto::{Envelope, Keystore, b64, random_bytes};
    use crate::dpop::ReplayCache;
    use crate::oidc::OidcRegistry;
    use crate::push::FcmClient;
    use crate::rate_limit::RateLimiter;
    use crate::store::{DeviceRow, SessionRow, Store, UserRow};

    #[tokio::test]
    async fn snapshot_locks_are_forgotten_once_released() {
        let hub = RelayHub::default();
        for _ in 0..50 {
            drop(hub.snapshot_guard(Uuid::now_v7()).await);
        }
        assert_eq!(hub.snapshot_locks(), 0, "released locks are not kept");

        // A lock that someone still waits for stays, and the waiter gets it.
        let machine = Uuid::now_v7();
        let first = hub.snapshot_guard(machine).await;
        let hub = Arc::new(hub);
        let waiter = tokio::spawn({
            let hub = Arc::clone(&hub);
            async move {
                let _second = hub.snapshot_guard(machine).await;
            }
        });
        while hub
            .snapshots
            .lock()
            .unwrap()
            .get(&machine)
            // The map, the first guard (twice: its lock and its hold) and
            // the waiter (its lock and the one it is waiting with).
            .is_none_or(|lock| Arc::strong_count(lock) < 5)
        {
            tokio::task::yield_now().await;
        }
        drop(first);
        assert_eq!(hub.snapshot_locks(), 1, "kept while the waiter needs it");
        waiter.await.expect("the waiter got the lock");
        assert_eq!(hub.snapshot_locks(), 0, "forgotten after the last release");

        // Many guards for one machine, held one after the other, never leave
        // more than one entry and none at the end.
        let mut tasks = Vec::new();
        for _ in 0..8 {
            let hub = Arc::clone(&hub);
            tasks.push(tokio::spawn(async move {
                let _guard = hub.snapshot_guard(machine).await;
                tokio::task::yield_now().await;
                assert!(hub.snapshot_locks() <= 1);
            }));
        }
        for task in tasks {
            task.await.expect("guard task");
        }
        assert_eq!(hub.snapshot_locks(), 0);
    }

    /// An `AppState` whose database is never dialled.
    ///
    /// The Activity arm answers before it touches storage, so a lazy pool is
    /// enough to drive the real `dispatch` path without Postgres.
    fn inert_state() -> AppState {
        inert_state_with(|_| {})
    }

    fn inert_state_with(tweak: impl FnOnce(&mut Config)) -> AppState {
        inert_state_on(
            "postgres://inert:inert@127.0.0.1:1/rein",
            Duration::from_millis(50),
            tweak,
        )
    }

    /// An `AppState` whose pool dials `database_url` and gives up on a
    /// connection after `acquire_timeout`.
    fn inert_state_on(
        database_url: &str,
        acquire_timeout: Duration,
        tweak: impl FnOnce(&mut Config),
    ) -> AppState {
        let mut config = Config {
            public_base_url: "http://localhost:8787".to_string(),
            database_url: database_url.to_string(),
            kek: b64(&random_bytes(32)),
            signing_key: Some(b64(&random_bytes(32))),
            allow_insecure: true,
            ..Config::default()
        };
        tweak(&mut config);
        let config = Arc::new(config);
        let pool = PgPoolOptions::new()
            .max_connections(1)
            .acquire_timeout(acquire_timeout)
            .connect_lazy(&config.database_url)
            .expect("a well-formed lazy pool URL");
        let store = Store::from_pool(pool);
        let http = reqwest::Client::new();
        let push = Arc::new(FcmClient::new(&config, http.clone()));
        let apns = Arc::new(crate::apns::ApnsClient::new(&config, http.clone()));
        // These sockets are served without a database to re-check them
        // against; the one test of that check turns it back on.
        let relay = Arc::new(RelayHub::new());
        relay
            .assume_credentials_live
            .store(true, std::sync::atomic::Ordering::Relaxed);
        AppState {
            keystore: Keystore::from_config(&config).expect("signing key"),
            envelope: Envelope::from_config(&config).expect("kek"),
            oidc: Arc::new(OidcRegistry::new(Arc::clone(&config)).expect("oidc")),
            relay,
            rate: Arc::new(RateLimiter::new()),
            replay: Arc::new(ReplayCache::default()),
            alerts: Arc::new(AlertService::new(
                store.clone(),
                Arc::clone(&push),
                Arc::clone(&apns),
                Duration::from_millis(1),
                Duration::from_secs(120),
            )),
            store,
            config,
            http,
            push,
            apns,
            started: std::time::Instant::now(),
        }
    }

    fn authed(kind: &str) -> Authenticated {
        let user = UserRow {
            id: Uuid::now_v7(),
            email: None,
            display_name: None,
            avatar_url: None,
            created_at: Utc::now(),
            require_device_approval: false,
            library_sync: true,
            library_sync_revision: 0,
        };
        let device = DeviceRow {
            id: Uuid::now_v7(),
            user_id: user.id,
            machine_id: (kind == "daemon").then(Uuid::now_v7),
            kind: kind.to_string(),
            name: "test device".to_string(),
            proof_public_key: vec![0; 32],
            noise_static_public_key: None,
            platform: None,
            last_seen: None,
            revoked_at: None,
            created_at: Utc::now(),
            host_machine_id: None,
        };
        let session = SessionRow {
            id: Uuid::now_v7(),
            family_id: Uuid::now_v7(),
            user_id: user.id,
            device_id: device.id,
            refresh_hash: "inert".to_string(),
            access_jti: Uuid::now_v7(),
            issued_at: Utc::now(),
            expires_at: Utc::now(),
            rotated_at: None,
            replaced_by: None,
            successor_secret: None,
            revoked_at: None,
            revoke_reason: None,
        };
        Authenticated {
            user,
            device,
            session,
            approval: None,
        }
    }

    /// A sign-in that never ends, for loops tested on their own.
    fn no_end() -> watch::Receiver<Option<CredentialEnd>> {
        watch::channel(None).1
    }

    fn frame(payload: Vec<u8>) -> RelayFrame {
        RelayFrame {
            conn_id: String::new(),
            kind: RelayFrameKind::Activity,
            payload,
        }
    }

    fn peer(
        device_id: Uuid,
        user_id: Uuid,
        machine_id: Option<Uuid>,
        depth: usize,
    ) -> (Peer, Outbox) {
        let (tx, rx) = outbox(1 << 20, depth);
        (
            Peer {
                device_id,
                connection_id: Uuid::now_v7(),
                announces_hello: false,
                user_id,
                machine_id,
                kind: if machine_id.is_some() {
                    "daemon"
                } else {
                    "desktop"
                }
                .to_string(),
                tx,
                connected_at: Utc::now(),
            },
            rx,
        )
    }

    // ADR-135: a sync notice reaches each daemon of the account once, on
    // its newest socket, and never an app or another account.
    #[tokio::test]
    async fn daemons_of_user_lists_each_daemon_once_on_its_newest_socket() {
        let hub = RelayHub::new();
        let user = Uuid::now_v7();
        let daemon = Uuid::now_v7();
        let machine = Uuid::now_v7();
        let (old, _old_rx) = peer(daemon, user, Some(machine), 8);
        let (mut new, _new_rx) = peer(daemon, user, Some(machine), 8);
        new.connected_at = old.connected_at + chrono::Duration::seconds(1);
        let newest = new.connection_id;
        hub.register(old).await;
        hub.register(new).await;
        let (other, _other_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 8);
        let other_connection = other.connection_id;
        hub.register(other).await;
        let (app, _app_rx) = peer(Uuid::now_v7(), user, None, 8);
        hub.register(app).await;
        let (stranger, _stranger_rx) =
            peer(Uuid::now_v7(), Uuid::now_v7(), Some(Uuid::now_v7()), 8);
        hub.register(stranger).await;

        let mut listed: Vec<Uuid> = hub
            .daemons_of_user(user)
            .into_iter()
            .map(|peer| peer.connection_id)
            .collect();
        listed.sort();
        let mut want = vec![newest, other_connection];
        want.sort();
        assert_eq!(listed, want);
    }

    #[test]
    fn delayed_connection_audits_can_be_ordered_across_socket_writers() {
        let machine = Some(Uuid::now_v7());
        let (first, second) = (Uuid::now_v7(), Uuid::now_v7());
        let start = stored_now();
        let later = start + chrono::Duration::seconds(1);
        let end = later + chrono::Duration::seconds(1);
        // The first writer only gets to its connected entry after the
        // replacement has already written both of its events.
        let connected = connection_details(second, machine, later, None);
        let closed = connection_details(second, machine, end, Some(SocketEnd::Idle));
        let delayed = connection_details(first, machine, start, None);
        assert_eq!(connected["connection_id"], closed["connection_id"]);
        assert_ne!(delayed["connection_id"], connected["connection_id"]);
        assert_eq!(delayed["event_at"], serde_json::json!(start));
        assert_eq!(connected["event_at"], serde_json::json!(later));
        assert_eq!(closed["event_at"], serde_json::json!(end));
        assert_eq!(closed["reason"], "idle");
        assert_eq!(connected["kind"], "daemon");
    }

    #[tokio::test]
    async fn a_cancelled_open_waiting_for_audit_space_leaves_no_session() {
        let hub = RelayHub::new();
        let (user, device, machine) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let (daemon, mut rx) = peer(device, user, Some(machine), 8);
        let opener = Opener {
            user_id: user,
            device_id: Uuid::now_v7(),
            own_machine: None,
            is_daemon: false,
        };
        let request = OpenRequest {
            machine_id: machine,
            service: RelayService::Secure,
        };
        let session = Session {
            conn_id: "open".to_owned(),
            client_device_id: opener.device_id,
            daemon_device_id: device,
            machine_id: machine,
            user_id: user,
            client_connection: Uuid::now_v7(),
            daemon_connection: daemon.connection_id,
        };
        hub.register(daemon).await;
        let (tx, mut log) = mpsc::channel(1);
        tx.send(RelayLogOp::TouchDevice(device)).await.unwrap();
        let open = || {
            hub.open(
                session.clone(),
                RelayFrame::open("open", machine.to_string()),
            )
        };
        {
            let mut blocked = std::pin::pin!(audit_open(&tx, opener, "open", request, open()));
            assert!(futures::poll!(&mut blocked).is_pending());
        }
        assert!(!hub.has_session("open"));
        assert!(rx.try_recv().is_err());
        assert!(matches!(log.try_recv(), Ok(RelayLogOp::TouchDevice(_))));
        audit_open(&tx, opener, "open", request, open())
            .await
            .unwrap();
        assert!(hub.has_session("open"));
        assert!(matches!(
            log.try_recv(),
            Ok(RelayLogOp::Audit {
                event: "relay.opened",
                ..
            })
        ));
    }

    #[tokio::test]
    async fn open_and_data_route_between_peers() {
        let hub = RelayHub::new();
        let machine = Uuid::now_v7();
        let daemon = Uuid::now_v7();
        let client = Uuid::now_v7();
        let user = Uuid::now_v7();
        let (daemon_peer, mut daemon_rx) = peer(daemon, user, Some(machine), 8);
        let (client_peer, mut client_rx) = peer(client, user, None, 8);
        let daemon_connection = daemon_peer.connection_id;
        let client_connection = client_peer.connection_id;
        hub.register(daemon_peer).await;
        hub.register(client_peer).await;
        assert!(hub.machine_online(machine).await);

        let session = Session {
            conn_id: "c1".to_string(),
            client_device_id: client,
            daemon_device_id: daemon,
            machine_id: machine,
            user_id: user,
            client_connection,
            daemon_connection,
        };
        hub.open(session, RelayFrame::open("c1", machine.to_string()))
            .await
            .unwrap();
        let open = daemon_rx.recv().await.unwrap();
        assert!(
            matches!(open, RelayServerEvent::Frame { frame } if frame.kind == RelayFrameKind::Open)
        );

        hub.route(client_connection, RelayFrame::data("c1", b"ping".to_vec()))
            .await
            .unwrap();
        let forwarded = daemon_rx.recv().await.unwrap();
        match forwarded {
            RelayServerEvent::Frame { frame } => {
                assert_eq!(frame.kind, RelayFrameKind::Data);
                assert_eq!(frame.payload, b"ping");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        hub.route(daemon_connection, RelayFrame::data("c1", b"pong".to_vec()))
            .await
            .unwrap();
        let back = client_rx.recv().await.unwrap();
        assert!(matches!(back, RelayServerEvent::Frame { frame } if frame.payload == b"pong"));

        // A third device cannot inject into someone else's session.
        let outsider = Uuid::now_v7();
        let (outsider_peer, _) = peer(outsider, user, None, 2);
        let outsider_connection = outsider_peer.connection_id;
        hub.register(outsider_peer).await;
        let error = hub
            .route(outsider_connection, RelayFrame::data("c1", b"x".to_vec()))
            .await
            .unwrap_err();
        assert_eq!(error.body().code, "session_forbidden");

        // Closing removes the session.
        hub.route(client_connection, RelayFrame::close("c1"))
            .await
            .unwrap();
        let closed = daemon_rx.recv().await.unwrap();
        assert!(
            matches!(closed, RelayServerEvent::Frame { frame } if frame.kind == RelayFrameKind::Close)
        );
        assert_eq!(
            hub.route(client_connection, RelayFrame::data("c1", b"x".to_vec()))
                .await
                .unwrap_err()
                .body()
                .code,
            "session_not_found"
        );
    }

    #[tokio::test]
    async fn unregister_reports_sessions_and_clears_presence() {
        let hub = RelayHub::new();
        let machine = Uuid::now_v7();
        let daemon = Uuid::now_v7();
        let client = Uuid::now_v7();
        let user = Uuid::now_v7();
        let (daemon_peer, _daemon_rx) = peer(daemon, user, Some(machine), 8);
        let daemon_connection = daemon_peer.connection_id;
        let (client_peer, _client_rx) = peer(client, user, None, 8);
        let client_connection = client_peer.connection_id;
        hub.register(daemon_peer).await;
        hub.register(client_peer).await;
        hub.open(
            Session {
                conn_id: "c1".to_string(),
                client_device_id: client,
                daemon_device_id: daemon,
                machine_id: machine,
                user_id: user,
                client_connection,
                daemon_connection,
            },
            RelayFrame::open("c1", machine.to_string()),
        )
        .await
        .unwrap();
        let closed = hub.unregister(daemon, daemon_connection).await;
        assert!(closed.live, "the live socket reported its sessions");
        let sessions = closed.sessions;
        assert_eq!(sessions.len(), 1);
        assert_eq!(sessions[0].conn_id, "c1");
        assert!(!hub.machine_online(machine).await);
        assert!(hub.online_machines(user).await.is_empty());
    }

    #[tokio::test]
    async fn a_replaced_sockets_session_is_closed_for_its_partner() {
        // A session belongs to the socket that opened it. When the daemon
        // reconnects, the old socket's session must go: its partner is told,
        // and the old conn_id can no longer reach the replacement.
        let hub = RelayHub::new();
        let machine = Uuid::now_v7();
        let daemon = Uuid::now_v7();
        let client = Uuid::now_v7();
        let user = Uuid::now_v7();
        let (daemon_peer, mut daemon_rx) = peer(daemon, user, Some(machine), 8);
        let old_connection = daemon_peer.connection_id;
        let (client_peer, mut client_rx) = peer(client, user, None, 8);
        let client_connection = client_peer.connection_id;
        hub.register(daemon_peer).await;
        hub.register(client_peer).await;
        hub.open(
            Session {
                conn_id: "c1".to_string(),
                client_device_id: client,
                daemon_device_id: daemon,
                machine_id: machine,
                user_id: user,
                client_connection,
                daemon_connection: old_connection,
            },
            RelayFrame::open("c1", machine.to_string()),
        )
        .await
        .unwrap();
        match daemon_rx.recv().await.expect("open") {
            RelayServerEvent::Frame { frame } => assert_eq!(frame.kind, RelayFrameKind::Open),
            other => panic!("unexpected event: {other:?}"),
        }

        // The daemon reconnects; its new socket is the device's live peer.
        let (replacement, mut replacement_rx) = peer(daemon, user, Some(machine), 8);
        hub.register(replacement).await;

        // The old socket closes. It did not own the device any more, but its
        // own session still has to go.
        let closed = hub.unregister(daemon, old_connection).await;
        assert!(
            !closed.live,
            "a replaced socket claimed the device went away"
        );
        assert_eq!(
            closed.sessions.len(),
            1,
            "a replaced socket's session was left behind"
        );
        assert_eq!(closed.sessions[0].conn_id, "c1");
        hub.close_partners(old_connection, closed.sessions).await;
        match client_rx.recv().await.expect("the partner is connected") {
            RelayServerEvent::Frame { frame } => {
                assert_eq!(frame.kind, RelayFrameKind::Close);
                assert_eq!(frame.conn_id, "c1");
            }
            other => panic!("unexpected event: {other:?}"),
        }

        // The removal is also what stops the old conn_id from routing to the
        // replacement.
        let error = hub
            .route(client_connection, RelayFrame::data("c1", b"late".to_vec()))
            .await
            .unwrap_err();
        assert_eq!(error.body().code, "session_not_found");
        assert!(
            replacement_rx.try_recv().is_err(),
            "a frame reached the replacement under the old conn_id"
        );
        assert!(
            hub.online(daemon).await,
            "closing the replaced socket marked the live one offline"
        );
    }

    #[tokio::test]
    async fn a_queued_hello_survives_disconnect_but_never_a_replacement() {
        let hub = RelayHub::new();
        let machine = Uuid::now_v7();
        let daemon = Uuid::now_v7();
        let user = Uuid::now_v7();
        let (old, _rx) = peer(daemon, user, Some(machine), 8);
        let connection = old.connection_id;
        let generation = hub.register(old).await;
        let (_, drain) = hub.unregister_for_drain(daemon, connection);
        assert!(!hub.online(daemon).await);
        assert!(hub.owns_presence(daemon, generation).await);

        let (new, _rx) = peer(daemon, user, Some(machine), 8);
        let connection = new.connection_id;
        let replacement = hub.register(new).await;
        assert!(!hub.owns_presence(daemon, generation).await);
        drop(drain);
        assert!(hub.owns_presence(daemon, replacement).await);
        let (_, drain) = hub.unregister_for_drain(daemon, connection);
        drop(drain);
        assert_eq!(hub.generation(daemon).await, 0);
        assert!(!hub.owns_presence(daemon, generation).await);
    }

    #[tokio::test]
    async fn a_reconnect_before_the_offline_write_keeps_the_new_presence() {
        // A daemon's socket unregisters, and the reconnect lands before the
        // offline write runs. The offline write's generation check must see
        // that the new connection owns presence, so it is never overwritten.
        let hub = RelayHub::new();
        let machine = Uuid::now_v7();
        let daemon = Uuid::now_v7();
        let user = Uuid::now_v7();
        let (old_peer, _old_rx) = peer(daemon, user, Some(machine), 8);
        let old_connection = old_peer.connection_id;
        let old_generation = hub.register(old_peer).await;
        assert!(hub.owns_presence(daemon, old_generation).await);

        let closed = hub.unregister(daemon, old_connection).await;
        assert!(closed.live);

        // The reconnect happens between `unregister` and the offline update.
        let (new_peer, _new_rx) = peer(daemon, user, Some(machine), 8);
        let new_generation = hub.register(new_peer).await;
        assert_ne!(old_generation, new_generation);

        assert!(
            !hub.owns_presence(daemon, old_generation).await,
            "the closing socket still believed it owned the device's presence"
        );
        assert!(hub.owns_presence(daemon, new_generation).await);
        assert!(
            hub.online(daemon).await,
            "the reconnected socket was reported offline"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_frame_waiting_on_a_daemon_that_went_offline_reports_offline() {
        // Not a replacement: the daemon just disconnects while a guest frame
        // waits for room. The exchange must say the machine is offline, not
        // that it reconnected.
        let hub = Arc::new(RelayHub::new());
        let machine = Uuid::now_v7();
        let daemon = Uuid::now_v7();
        let user = Uuid::now_v7();
        let (daemon_peer, old_rx) = peer(daemon, user, Some(machine), 1);
        let connection = daemon_peer.connection_id;
        hub.register(daemon_peer).await;
        hub.send(
            daemon,
            RelayServerEvent::Frame {
                frame: RelayFrame::data("fill", b"fill".to_vec()),
            },
        )
        .await
        .unwrap();

        let link = link_for(daemon, connection);
        let waiting = {
            let hub = Arc::clone(&hub);
            tokio::spawn(async move {
                hub.send_wait_to(
                    link,
                    RelayServerEvent::Frame {
                        frame: RelayFrame::data("c1", b"chunk".to_vec()),
                    },
                    Duration::from_secs(5),
                )
                .await
            })
        };
        while old_rx.budget().waiting() == 0 {
            tokio::task::yield_now().await;
        }
        hub.unregister(daemon, connection).await;

        let error = waiting
            .await
            .expect("the send task")
            .expect_err("a frame waiting on an offline daemon was accepted");
        assert_eq!(error.body().code, "peer_offline");

        // A frame sent after the daemon is gone gets the same answer.
        let error = hub
            .send_wait_to(
                link,
                RelayServerEvent::Frame {
                    frame: RelayFrame::data("c2", b"chunk".to_vec()),
                },
                Duration::from_secs(5),
            )
            .await
            .expect_err("a frame reached an offline daemon");
        assert_eq!(error.body().code, "peer_offline");
    }

    #[tokio::test(start_paused = true)]
    async fn a_frame_that_waited_for_capacity_never_enters_a_replaced_queue() {
        let hub = Arc::new(RelayHub::new());
        let machine = Uuid::now_v7();
        let daemon = Uuid::now_v7();
        let user = Uuid::now_v7();
        let (daemon_peer, mut old_rx) = peer(daemon, user, Some(machine), 1);
        let old_connection = daemon_peer.connection_id;
        hub.register(daemon_peer).await;
        // The old socket's queue is full, so the upload's frame must wait.
        hub.send(
            daemon,
            RelayServerEvent::Frame {
                frame: RelayFrame::data("fill", b"fill".to_vec()),
            },
        )
        .await
        .unwrap();

        let link = link_for(daemon, old_connection);
        let waiting = {
            let hub = Arc::clone(&hub);
            tokio::spawn(async move {
                hub.send_wait_to(
                    link,
                    RelayServerEvent::Frame {
                        frame: RelayFrame::data("c1", b"chunk".to_vec()),
                    },
                    Duration::from_secs(5),
                )
                .await
            })
        };
        // Drive the task until it is parked on the full queue, not for a while.
        while old_rx.budget().waiting() == 0 {
            tokio::task::yield_now().await;
        }
        assert_eq!(
            old_rx.budget().queued_events(),
            1,
            "only the filler is queued"
        );

        // The daemon reconnects while the frame is still waiting.
        let (replacement, mut replacement_rx) = peer(daemon, user, Some(machine), 8);
        hub.register(replacement).await;

        // The replacement lets the old socket go explicitly. The parked frame
        // fails at once, though its task still holds a clone of the old
        // sender and nobody read the old queue, and the old writer stops
        // instead of draining.
        let error = waiting
            .await
            .expect("the send task")
            .expect_err("a frame waiting on a replaced socket was accepted");
        assert_eq!(error.body().code, "guest_connection_replaced");
        assert!(old_rx.is_closed());
        assert!(
            old_rx.recv().await.is_none(),
            "the replaced socket's writer kept writing"
        );
        match old_rx
            .try_recv()
            .expect("the filler is still in the dead queue")
        {
            RelayServerEvent::Frame { frame } => assert_eq!(frame.conn_id, "fill"),
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(
            old_rx.try_recv().is_err(),
            "the chunk entered the replaced socket's queue"
        );
        assert!(
            replacement_rx.try_recv().is_err(),
            "the chunk reached the socket that replaced the one it began on"
        );
    }

    #[tokio::test]
    async fn a_full_control_lane_is_backpressure_not_an_unbounded_buffer() {
        let hub = RelayHub::new();
        let device = Uuid::now_v7();
        let (slow_peer, _rx) = peer(device, Uuid::now_v7(), None, 1);
        let overloaded = slow_peer.tx.overloaded();
        hub.register(slow_peer).await;
        let presence = || RelayServerEvent::Presence {
            presence: PresenceUpdate {
                machine_id: Uuid::now_v7().to_string(),
                online: true,
                last_seen: None,
                last_seen_at: None,
                online_since: None,
            },
        };
        for _ in 0..CONTROL_QUEUE_DEPTH {
            hub.send(device, presence()).await.unwrap();
        }
        let error = hub.send(device, presence()).await.unwrap_err();
        assert_eq!(error.body().code, "relay_backpressure");
        assert!(
            futures::FutureExt::now_or_never(overloaded.notified()).is_some(),
            "a socket that stopped reading was not flagged for dropping"
        );
    }
    #[tokio::test]
    async fn a_guest_exchange_is_bound_to_the_daemon_it_was_sent_to() {
        let hub = RelayHub::new();
        let daemon = DaemonLink {
            device_id: Uuid::now_v7(),
            connection_id: Uuid::now_v7(),
        };
        let other = DaemonLink {
            device_id: Uuid::now_v7(),
            connection_id: Uuid::now_v7(),
        };
        let waiter = hub.expect_guest("g1", daemon).await;
        // A different daemon claiming the same request id cannot answer it.
        assert!(
            !hub.complete_guest(
                other,
                rein_protocol::GuestHttpResponse {
                    request_id: "g1".into(),
                    status: 200,
                    chunked: false,
                    headers: Vec::new(),
                    body: b"stolen".to_vec(),
                    set_cookie: None,
                }
            )
            .await
        );
        // Nor can a stray chunk.
        assert!(
            !hub.complete_guest_chunk(
                other,
                rein_protocol::GuestHttpChunk {
                    request_id: "g1".into(),
                    seq: 0,
                    last: true,
                    body: b"stolen".to_vec(),
                }
            )
            .await
        );
        assert!(
            hub.complete_guest(
                daemon,
                rein_protocol::GuestHttpResponse {
                    request_id: "g1".into(),
                    status: 200,
                    chunked: false,
                    headers: Vec::new(),
                    body: b"hello".to_vec(),
                    set_cookie: None,
                }
            )
            .await
        );
        let answer = waiter.await.expect("answer");
        assert_eq!(answer.status, 200);
        assert_eq!(answer.body, b"hello");
    }

    /// Registers one daemon connection and returns the socket's id.
    async fn register_daemon(hub: &RelayHub, device: Uuid, announces_hello: bool) -> Uuid {
        let connection = Uuid::now_v7();
        let (tx, _rx) = outbox(1 << 20, 1);
        hub.register(Peer {
            device_id: device,
            connection_id: connection,
            announces_hello,
            user_id: Uuid::now_v7(),
            machine_id: Some(Uuid::now_v7()),
            kind: "daemon".to_owned(),
            tx,
            connected_at: chrono::Utc::now(),
        })
        .await;
        connection
    }

    #[tokio::test]
    async fn a_deleted_accounts_sockets_and_sessions_are_dropped_and_no_one_elses() {
        let hub = RelayHub::new();
        let (deleted, kept) = (Uuid::now_v7(), Uuid::now_v7());
        let mut queues = Vec::new();
        let mut peer = |user_id: Uuid, kind: &str| {
            let (tx, rx) = outbox(1 << 20, 4);
            queues.push(rx);
            Peer {
                device_id: Uuid::now_v7(),
                connection_id: Uuid::now_v7(),
                announces_hello: false,
                user_id,
                machine_id: (kind == "daemon").then(Uuid::now_v7),
                kind: kind.to_owned(),
                tx,
                connected_at: chrono::Utc::now(),
            }
        };
        let (daemon, phone, other) = (
            peer(deleted, "daemon"),
            peer(deleted, "mobile"),
            peer(kept, "daemon"),
        );
        for registered in [&daemon, &phone, &other] {
            hub.register(registered.clone()).await;
        }
        let session = |conn_id: &str, client: &Peer, daemon: &Peer| Session {
            conn_id: conn_id.to_owned(),
            client_device_id: client.device_id,
            daemon_device_id: daemon.device_id,
            machine_id: daemon.machine_id.unwrap(),
            user_id: client.user_id,
            client_connection: client.connection_id,
            daemon_connection: daemon.connection_id,
        };
        write_lock(&hub.sessions).insert("gone".into(), session("gone", &phone, &daemon));
        write_lock(&hub.sessions).insert("kept".into(), session("kept", &other, &other));
        // Only the hub may hold a socket's sender, as in `handle_socket`.
        let (daemon_id, phone_id, other_id) = (daemon.device_id, phone.device_id, other.device_id);
        drop((daemon, phone, other));

        assert_eq!(hub.disconnect_user(deleted).await, 2);

        assert!(!hub.online(daemon_id).await);
        assert!(!hub.online(phone_id).await);
        assert!(hub.online(other_id).await);
        {
            let sessions = read_lock(&hub.sessions);
            assert!(!sessions.contains_key("gone"));
            assert!(sessions.contains_key("kept"));
        }
        // The hub held the only sender of each dropped socket, so its writer
        // sees the queue close and shuts the socket.
        assert!(queues[0].recv().await.is_none());
        assert!(queues[1].recv().await.is_none());
        assert!(queues[2].try_recv().is_err());
        assert!(!queues[2].is_closed());
    }

    #[tokio::test]
    async fn a_revoked_devices_sockets_close_and_its_sessions_end_on_the_other_side() {
        let hub = RelayHub::new();
        let user = Uuid::now_v7();
        let machine = Uuid::now_v7();
        let (daemon, mut daemon_rx) = peer(Uuid::now_v7(), user, Some(machine), 16);
        let (phone, mut phone_rx) = peer(Uuid::now_v7(), user, None, 16);
        let (tab, mut tab_rx) = peer(phone.device_id, user, None, 16);
        let (laptop, mut laptop_rx) = peer(Uuid::now_v7(), user, None, 16);
        for registered in [&daemon, &phone, &tab, &laptop] {
            hub.register(registered.clone()).await;
        }
        let session = |conn_id: &str, client: &Peer| Session {
            conn_id: conn_id.to_owned(),
            client_device_id: client.device_id,
            daemon_device_id: daemon.device_id,
            machine_id: machine,
            user_id: user,
            client_connection: client.connection_id,
            daemon_connection: daemon.connection_id,
        };
        {
            let mut sessions = write_lock(&hub.sessions);
            sessions.insert("phone".into(), session("phone", &phone));
            sessions.insert("tab".into(), session("tab", &tab));
            sessions.insert("laptop".into(), session("laptop", &laptop));
        }
        let (phone_id, laptop_id, daemon_id) =
            (phone.device_id, laptop.device_id, daemon.device_id);
        drop((daemon, phone, tab, laptop));

        let dropped = hub.disconnect_devices(&[phone_id]).await;
        assert_eq!(dropped.len(), 2, "both of the phone's sockets close");
        drop(dropped);
        assert!(!hub.online(phone_id).await);
        assert!(hub.online(laptop_id).await && hub.online(daemon_id).await);
        // The phone's writers end, so its sockets close.
        assert!(phone_rx.recv().await.is_none());
        assert!(tab_rx.recv().await.is_none());
        // The daemon hears that both of the phone's sessions ended; the
        // laptop's session and socket are untouched.
        let mut closed = Vec::new();
        while let Ok(event) = daemon_rx.try_recv() {
            if let RelayServerEvent::Frame { frame } = event
                && frame.kind == RelayFrameKind::Close
            {
                closed.push(frame.conn_id);
            }
        }
        closed.sort();
        assert_eq!(closed, vec!["phone".to_owned(), "tab".to_owned()]);
        {
            let sessions = read_lock(&hub.sessions);
            assert_eq!(sessions.keys().collect::<Vec<_>>(), vec!["laptop"]);
        }
        assert!(laptop_rx.try_recv().is_err() && !laptop_rx.is_closed());
        // A revoked phone's generation is gone, so a socket that registered
        // just before the revoke cannot publish itself online afterwards.
        assert!(!read_lock(&hub.generations).contains_key(&phone_id));

        // Revoking the computer drops its daemon and tells the laptop.
        hub.disconnect_devices(&[daemon_id]).await;
        assert!(daemon_rx.recv().await.is_none());
        assert!(matches!(
            laptop_rx.recv().await,
            Some(RelayServerEvent::Frame { frame }) if frame.kind == RelayFrameKind::Close
        ));
        assert!(read_lock(&hub.sessions).is_empty());
    }

    #[tokio::test]
    async fn the_peer_indexes_generations_and_presence_locks_empty_with_the_last_socket() {
        let hub = RelayHub::new();
        let mut live = Vec::new();
        let mut outboxes = Vec::new();
        for index in 0..50 {
            let user = Uuid::now_v7();
            let machine = (index % 2 == 0).then(Uuid::now_v7);
            let (socket, rx) = peer(Uuid::now_v7(), user, machine, 4);
            let generation = hub.register(socket.clone()).await;
            {
                let _guard = hub.presence_guard(socket.device_id).await;
                assert!(hub.owns_presence(socket.device_id, generation).await);
            }
            let publication = socket
                .is_daemon()
                .then(|| hub.publish_online(socket.device_id, generation));
            live.push((
                socket.device_id,
                socket.connection_id,
                generation,
                publication,
            ));
            outboxes.push(rx);
        }
        assert_eq!(read_lock(&hub.peers).index_sizes(), [50, 50, 50, 25]);
        for (device, connection, generation, publication) in live {
            assert!(hub.unregister(device, connection).await.live);
            assert_eq!(
                hub.may_publish_offline(device, generation).await,
                publication.is_some()
            );
        }
        assert_eq!(read_lock(&hub.peers).index_sizes(), [0, 0, 0, 0]);
        assert!(read_lock(&hub.generations).is_empty());
        assert!(read_lock(&hub.published).is_empty());
        assert!(hub.presence_locks.lock().unwrap().is_empty());
    }

    #[tokio::test]
    async fn a_replacement_that_fails_credentials_leaves_cleanup_to_the_last_publisher() {
        let hub = RelayHub::new();
        let (device, user, machine) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let (first, _rx) = peer(device, user, Some(machine), 4);
        let old = hub.register(first.clone()).await;
        let _published = hub.publish_online(device, old);
        let (_, _drain) = hub.unregister_for_drain(device, first.connection_id);
        let (second, _rx) = peer(device, user, Some(machine), 4);
        let new = hub.register(second.clone()).await;
        assert!(hub.may_publish_offline(device, old).await);
        assert!(!hub.may_publish_offline(device, new).await);
        // The failed credential recheck unregisters without publishing.
        hub.unregister(device, second.connection_id).await;
        assert!(hub.may_publish_offline(device, old).await);
        assert!(!hub.may_publish_offline(device, new).await);
    }

    #[tokio::test]
    async fn a_replaced_socket_cannot_report_offline_once_the_device_is_gone_and_back() {
        let hub = RelayHub::new();
        let (device, user, machine) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let (first, _first_rx) = peer(device, user, Some(machine), 4);
        let old = hub.register(first.clone()).await;
        let _first = hub.publish_online(device, old);
        hub.unregister(device, first.connection_id).await;
        // A new socket registers before the old one's offline write runs.
        let (second, _second_rx) = peer(device, user, Some(machine), 4);
        let new = hub.register(second).await;
        let _second = hub.publish_online(device, new);
        assert_ne!(old, new, "generations are never reused");
        assert!(!hub.may_publish_offline(device, old).await);
        assert!(hub.owns_presence(device, new).await);
        assert_eq!(hub.daemon_for_machine(machine).await, Some(device));
    }

    /// The link one registered daemon socket represents.
    fn link_for(device: Uuid, connection: Uuid) -> DaemonLink {
        DaemonLink {
            device_id: device,
            connection_id: connection,
        }
    }

    fn admission_hello() -> rein_protocol::RelayHello {
        rein_protocol::RelayHello {
            features: vec![rein_protocol::RELAY_FEATURE_GUEST_ADMISSION.to_owned()],
        }
    }

    #[tokio::test]
    async fn a_hello_that_arrives_during_the_grace_still_negotiates() {
        // A daemon that just opened its socket may not have sent its hello
        // when the browser's request arrives. The window must not read as an
        // older build.
        let hub = Arc::new(RelayHub::new());
        let daemon = Uuid::now_v7();
        let connection = register_daemon(&hub, daemon, true).await;
        let announcing = Arc::clone(&hub);
        tokio::spawn(async move {
            tokio::time::sleep(Duration::from_millis(50)).await;
            announcing
                .announce(daemon, connection, admission_hello())
                .await;
        });
        assert_eq!(
            hub.guest_admission(link_for(daemon, connection), Duration::from_secs(2))
                .await,
            GuestAdmission::Announced,
            "a hello inside the grace was treated as an older daemon"
        );
    }

    #[tokio::test]
    async fn a_connection_that_promised_a_hello_fails_closed_until_it_arrives() {
        // A socket that marked itself as current must never be mistaken for an
        // older daemon, however late its hello is: no body may stream before
        // it says what it supports.
        let hub = RelayHub::new();
        let daemon = Uuid::now_v7();
        let connection = register_daemon(&hub, daemon, true).await;
        assert_eq!(
            hub.guest_admission(link_for(daemon, connection), Duration::from_millis(50))
                .await,
            GuestAdmission::Unknown,
            "an unannounced current connection kept a legacy decision"
        );
    }

    #[tokio::test]
    async fn two_waiters_both_see_one_hello() {
        // A waking primitive that keeps one permit, or wakes one waiter, loses
        // this: the second guest request would sit out the whole grace and
        // report an older daemon even though the hello arrived.
        let hub = Arc::new(RelayHub::new());
        let daemon = Uuid::now_v7();
        let connection = register_daemon(&hub, daemon, true).await;
        let link = link_for(daemon, connection);
        let waiter = |hub: Arc<RelayHub>| {
            tokio::spawn(async move { hub.guest_admission(link, Duration::from_secs(5)).await })
        };
        let first = waiter(Arc::clone(&hub));
        let second = waiter(Arc::clone(&hub));
        // Let both register before the single hello.
        tokio::time::sleep(Duration::from_millis(50)).await;
        hub.announce(daemon, connection, admission_hello()).await;
        // Both must wake on the hello itself, not sit out the grace and only
        // learn the answer from the timeout re-check.
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), first)
                .await
                .expect("the first waiter was not woken by the hello")
                .expect("first waiter"),
            GuestAdmission::Announced,
            "the first waiter missed the hello"
        );
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), second)
                .await
                .expect("the second waiter was not woken by the hello")
                .expect("second waiter"),
            GuestAdmission::Announced,
            "the second waiter missed the hello"
        );
    }

    #[tokio::test]
    async fn a_connection_that_predates_hellos_keeps_the_legacy_path() {
        let hub = RelayHub::new();
        let daemon = Uuid::now_v7();
        let connection = register_daemon(&hub, daemon, false).await;
        let started = std::time::Instant::now();
        assert_eq!(
            hub.guest_admission(link_for(daemon, connection), Duration::from_secs(5))
                .await,
            GuestAdmission::Legacy
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a pre-hello connection waited for a hello it cannot send"
        );
    }

    #[tokio::test]
    async fn a_hello_without_the_feature_is_an_answer_not_a_timeout() {
        let hub = RelayHub::new();
        let daemon = Uuid::now_v7();
        let connection = register_daemon(&hub, daemon, true).await;
        hub.announce(
            daemon,
            connection,
            rein_protocol::RelayHello { features: vec![] },
        )
        .await;
        let started = std::time::Instant::now();
        assert_eq!(
            hub.guest_admission(link_for(daemon, connection), Duration::from_secs(5))
                .await,
            GuestAdmission::Legacy
        );
        assert!(
            started.elapsed() < Duration::from_secs(1),
            "a hello without the feature waited for the grace to expire"
        );
    }

    #[tokio::test]
    async fn a_close_from_a_replaced_socket_leaves_the_new_ones_hello() {
        // The old socket closing after a reconnect must not erase the new
        // socket's state; the new one is still waiting for its own hello.
        let hub = RelayHub::new();
        let daemon = Uuid::now_v7();
        let previous = register_daemon(&hub, daemon, true).await;
        hub.announce(daemon, previous, admission_hello()).await;
        let current = register_daemon(&hub, daemon, true).await;
        let closed = hub.unregister(daemon, previous).await;
        assert!(
            !closed.live,
            "a replaced socket reported the device as present"
        );
        assert!(
            closed.sessions.is_empty(),
            "a replaced socket reported sessions it no longer owns"
        );
        // The old socket closing must not report the device offline: the new
        // connection is the device's presence now.
        assert!(
            hub.online(daemon).await,
            "a replaced socket's close marked the live connection offline"
        );
        assert_eq!(
            hub.guest_admission(link_for(daemon, current), Duration::from_millis(50))
                .await,
            GuestAdmission::Unknown,
            "a replaced socket's close erased the new socket's hello state"
        );
        hub.announce(daemon, current, admission_hello()).await;
        assert_eq!(
            hub.guest_admission(link_for(daemon, current), Duration::from_millis(50))
                .await,
            GuestAdmission::Announced
        );
    }

    #[tokio::test]
    async fn a_late_hello_from_a_replaced_socket_is_ignored() {
        // Capability belongs to the connection: a new socket starts unknown,
        // and the previous socket's hello must not announce for it.
        let hub = RelayHub::new();
        let daemon = Uuid::now_v7();
        let previous = register_daemon(&hub, daemon, true).await;
        let current = register_daemon(&hub, daemon, true).await;
        hub.announce(daemon, previous, admission_hello()).await;
        assert_eq!(
            hub.guest_admission(link_for(daemon, current), Duration::from_millis(50))
                .await,
            GuestAdmission::Unknown,
            "a replaced socket's hello spoke for the new one"
        );
        hub.announce(daemon, current, admission_hello()).await;
        assert_eq!(
            hub.guest_admission(link_for(daemon, current), Duration::from_millis(50))
                .await,
            GuestAdmission::Announced
        );
    }

    #[tokio::test]
    async fn an_upload_starts_only_after_the_daemon_admits_it() {
        let hub = RelayHub::new();
        let daemon = DaemonLink {
            device_id: Uuid::now_v7(),
            connection_id: Uuid::now_v7(),
        };
        let other = DaemonLink {
            device_id: Uuid::now_v7(),
            connection_id: Uuid::now_v7(),
        };
        let exchange = hub.expect_guest_exchange("g1", daemon).await;
        // A different device cannot admit another machine's upload.
        assert!(
            !hub.admit_guest(other, "g1").await,
            "another device admitted the upload"
        );
        assert!(hub.admit_guest(daemon, "g1").await);
        exchange
            .admission
            .await
            .expect("the admission never reached the browser");
        // One admission per exchange: a repeat cannot restart the upload.
        assert!(!hub.admit_guest(daemon, "g1").await);
    }

    #[tokio::test]
    async fn a_refused_upload_never_gets_an_admission() {
        let hub = RelayHub::new();
        let daemon = DaemonLink {
            device_id: Uuid::now_v7(),
            connection_id: Uuid::now_v7(),
        };
        let exchange = hub.expect_guest_exchange("g1", daemon).await;
        assert!(
            hub.complete_guest(
                daemon,
                rein_protocol::GuestHttpResponse {
                    request_id: "g1".into(),
                    status: 410,
                    chunked: false,
                    headers: Vec::new(),
                    body: b"gone".to_vec(),
                    set_cookie: None,
                }
            )
            .await
        );
        assert!(
            exchange.admission.await.is_err(),
            "a refused upload was told to send its body"
        );
        assert_eq!(hub.pending_guests().await, 0);
    }

    #[tokio::test]
    async fn a_chunked_guest_answer_is_reassembled_in_order() {
        let hub = RelayHub::new();
        let daemon = DaemonLink {
            device_id: Uuid::now_v7(),
            connection_id: Uuid::now_v7(),
        };
        let waiter = hub.expect_guest("g1", daemon).await;
        assert!(
            hub.complete_guest(
                daemon,
                rein_protocol::GuestHttpResponse {
                    request_id: "g1".into(),
                    status: 200,
                    chunked: true,
                    headers: Vec::new(),
                    body: Vec::new(),
                    set_cookie: None,
                }
            )
            .await
        );
        for (seq, last, text) in [(0, false, "hel"), (1, true, "lo")] {
            assert!(
                hub.complete_guest_chunk(
                    daemon,
                    rein_protocol::GuestHttpChunk {
                        request_id: "g1".into(),
                        seq,
                        last,
                        body: text.as_bytes().to_vec(),
                    }
                )
                .await
            );
        }
        let answer = waiter.await.expect("answer");
        assert_eq!(answer.body, b"hello");
    }

    #[tokio::test]
    async fn a_forgotten_guest_waiter_never_receives_an_answer() {
        let hub = RelayHub::new();
        let daemon = DaemonLink {
            device_id: Uuid::now_v7(),
            connection_id: Uuid::now_v7(),
        };
        let dropped = hub.expect_guest("g2", daemon).await;
        hub.forget_guest("g2").await;
        assert!(
            !hub.complete_guest(
                daemon,
                rein_protocol::GuestHttpResponse {
                    request_id: "g2".into(),
                    status: 204,
                    chunked: false,
                    headers: Vec::new(),
                    body: Vec::new(),
                    set_cookie: None,
                }
            )
            .await
        );
        assert!(dropped.await.is_err(), "the forgotten waiter got an answer");
    }

    fn chunked_answer(request_id: &str) -> rein_protocol::GuestHttpResponse {
        rein_protocol::GuestHttpResponse {
            request_id: request_id.into(),
            status: 200,
            chunked: true,
            headers: Vec::new(),
            body: Vec::new(),
            set_cookie: None,
        }
    }

    #[tokio::test]
    async fn forgetting_a_half_arrived_chunked_answer_leaves_no_body() {
        let hub = RelayHub::new();
        let daemon = DaemonLink {
            device_id: Uuid::now_v7(),
            connection_id: Uuid::now_v7(),
        };
        let waiter = hub.expect_guest("g1", daemon).await;
        assert!(
            hub.complete_guest(daemon, chunked_answer("g1")).await,
            "the chunked answer did not start"
        );
        assert!(
            hub.complete_guest_chunk(
                daemon,
                rein_protocol::GuestHttpChunk {
                    request_id: "g1".into(),
                    seq: 0,
                    last: false,
                    body: b"half".to_vec(),
                }
            )
            .await
        );

        // Both proxy error paths call `forget_guest`; the second call is the
        // other path racing the same exchange.
        hub.forget_guest("g1").await;
        hub.forget_guest("g1").await;
        assert_eq!(hub.pending_guests().await, 0);
        assert!(
            hub.guests.read().await.bodies.is_empty(),
            "a forgotten answer kept its half-arrived body"
        );
        // A late chunk cannot resurrect the exchange.
        assert!(
            !hub.complete_guest_chunk(
                daemon,
                rein_protocol::GuestHttpChunk {
                    request_id: "g1".into(),
                    seq: 1,
                    last: true,
                    body: b"rest".to_vec(),
                }
            )
            .await
        );
        assert!(waiter.await.is_err(), "a forgotten waiter got an answer");
    }

    #[tokio::test]
    async fn an_answer_arriving_after_the_cleanup_is_dropped_whole() {
        let hub = RelayHub::new();
        let daemon = DaemonLink {
            device_id: Uuid::now_v7(),
            connection_id: Uuid::now_v7(),
        };
        let waiter = hub.expect_guest("g3", daemon).await;
        // The cleanup runs first: the error path that failed before the daemon
        // could answer wins the race.
        hub.forget_guest("g3").await;
        assert!(
            !hub.complete_guest(daemon, chunked_answer("g3")).await,
            "an answer started after its exchange was forgotten"
        );
        assert!(
            hub.guests.read().await.bodies.is_empty(),
            "the forgotten exchange still holds a body"
        );
        assert!(waiter.await.is_err(), "the forgotten waiter got an answer");
    }

    #[tokio::test]
    async fn a_cleanup_cancelled_while_it_runs_still_forgets_the_exchange() {
        // A browser that disconnects inside the cleanup drops the handler
        // future at an await. The guard must still be armed there, or the
        // waiter (and any half-arrived body) stays in the relay forever.
        let hub = Arc::new(RelayHub::new());
        let daemon = DaemonLink {
            device_id: Uuid::now_v7(),
            connection_id: Uuid::now_v7(),
        };
        let _waiter = hub.expect_guest("g1", daemon).await;
        // Hold the book so the cleanup is genuinely mid-await when cancelled.
        let book = hub.guests.write().await;
        let task = {
            let hub = Arc::clone(&hub);
            tokio::spawn(async move {
                let mut guard =
                    crate::api::GuestExchangeGuard::new(Arc::clone(&hub), "g1".to_owned());
                let outcome: crate::error::Result<()> =
                    Err(crate::error::AppError::internal("the daemon went away"));
                crate::api::settle_exchange(&mut guard, outcome).await
            })
        };
        tokio::time::sleep(Duration::from_millis(50)).await;
        task.abort();
        let _ = task.await;
        drop(book);
        tokio::time::timeout(Duration::from_secs(5), async {
            while hub.pending_guests().await > 0 {
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("a cancelled cleanup left its waiter behind");
    }

    #[tokio::test]
    async fn a_hello_seen_only_at_the_deadline_is_still_an_answer() {
        // The wakeup primitive cannot keep a permit for a waiter that has not
        // registered yet, so a hello can land between the last read and the
        // wait. The deadline reads once more instead of calling that a timeout.
        let hub = Arc::new(RelayHub::new());
        let daemon = Uuid::now_v7();
        let connection = register_daemon(&hub, daemon, true).await;
        let link = link_for(daemon, connection);
        let waiting = Arc::clone(&hub);
        let waiter = tokio::spawn(async move {
            waiting
                .guest_admission(link, Duration::from_millis(120))
                .await
        });
        tokio::time::sleep(Duration::from_millis(40)).await;
        // Published without waking anyone, exactly the missed-notification
        // window the final read exists for.
        write_lock(&hub.features).insert(
            daemon,
            PeerHello {
                connection,
                state: HelloState::Greeted(vec![
                    rein_protocol::RELAY_FEATURE_GUEST_ADMISSION.to_owned(),
                ]),
            },
        );
        assert_eq!(
            waiter.await.expect("waiter"),
            GuestAdmission::Announced,
            "a hello visible at the deadline was reported as a timeout"
        );
    }

    #[test]
    fn a_client_activity_frame_publishes_nothing_and_a_bad_payload_is_refused() {
        let activity = rein_protocol::AgentActivity {
            thread_id: rein_protocol::ThreadId::new("th_test"),
            thread_title: "Fix the thing".into(),
            project_name: "rein".into(),
            state: rein_protocol::AgentAlertState::Approval,
            at: chrono::Utc::now(),
            transition: "t1".into(),
        };
        let payload = serde_json::to_vec(&activity).expect("serialise activity");

        // A phone's Activity frame is gated before anything can be alerted.
        assert_eq!(
            activity_payload("mobile", &payload).expect("a client frame is not an error"),
            None
        );

        // A daemon's malformed frame is refused with the wire error.
        let error = activity_payload("daemon", b"{ not json").unwrap_err();
        assert_eq!(error.body().code, "activity_invalid");

        // A daemon's valid frame is the one transition handed to the alerts.
        assert_eq!(
            activity_payload("daemon", &payload).expect("a daemon frame is read"),
            Some(activity)
        );
    }

    #[tokio::test]
    async fn dispatch_ignores_a_phones_activity_frame_and_refuses_a_malformed_daemon_one() {
        // The gate must hold on the real frame path, not just in the payload
        // parser: a phone must never alert the account, and a daemon's broken
        // payload must be a wire error.
        let state = inert_state();
        let activity = rein_protocol::AgentActivity {
            thread_id: rein_protocol::ThreadId::new("th_test"),
            thread_title: "Fix the thing".into(),
            project_name: "rein".into(),
            state: rein_protocol::AgentAlertState::Approval,
            at: Utc::now(),
            transition: "t1".into(),
        };
        let payload = serde_json::to_vec(&activity).expect("serialise activity");

        let (log_tx, _log_rx) = mpsc::channel(RELAY_LOG_QUEUE_CAPACITY);
        let phone = authed("mobile");
        let mut work = SocketWork::new(&phone, log_tx.clone());
        dispatch(&state, &phone, frame(payload), Uuid::now_v7(), &mut work)
            .await
            .expect("a phone's activity frame is ignored, not an error");
        assert_eq!(
            state
                .alerts
                .ingested
                .load(std::sync::atomic::Ordering::SeqCst),
            0,
            "a phone's activity frame reached the alerts"
        );

        let daemon = authed("daemon");
        let mut work = SocketWork::new(&daemon, log_tx);
        let error = dispatch(
            &state,
            &daemon,
            frame(b"{ not json".to_vec()),
            Uuid::now_v7(),
            &mut work,
        )
        .await
        .expect_err("a malformed daemon payload is refused");
        assert_eq!(error.body().code, "activity_invalid");
    }

    // ---- liveness, backpressure, restarts, multiple sockets (ADR-089) ----

    type Inbound = futures::channel::mpsc::UnboundedSender<
        std::result::Result<Message, std::convert::Infallible>,
    >;

    /// One end of a socket served by `serve_peer`, without a network.
    struct FakeSocket {
        /// What the peer sends. Kept alive: dropping it ends the stream.
        inbound: Inbound,
        /// What the relay wrote to the peer.
        outbound: futures::channel::mpsc::UnboundedReceiver<Message>,
    }

    impl FakeSocket {
        /// Everything the relay has written so far.
        fn written(&mut self) -> Vec<Message> {
            let mut out = Vec::new();
            while let Ok(message) = self.outbound.try_recv() {
                out.push(message);
            }
            out
        }
    }

    fn spawn_peer(
        state: &AppState,
        authed: Authenticated,
    ) -> (FakeSocket, tokio::task::JoinHandle<SocketEnd>) {
        spawn_peer_framed(state, authed, false)
    }

    /// [`spawn_peer`] for a socket that asked for binary data frames or not.
    fn spawn_peer_framed(
        state: &AppState,
        authed: Authenticated,
        binary_data: bool,
    ) -> (FakeSocket, tokio::task::JoinHandle<SocketEnd>) {
        let (inbound, stream) = futures::channel::mpsc::unbounded();
        let (sink, outbound) = futures::channel::mpsc::unbounded();
        let task = tokio::spawn(serve_peer(
            state.clone(),
            sink,
            stream,
            authed,
            false,
            binary_data,
            Liveness::RELAY,
        ));
        (FakeSocket { inbound, outbound }, task)
    }

    /// The connection a device's newest socket registered under.
    async fn connection_of(hub: &RelayHub, device: Uuid) -> Uuid {
        loop {
            if let Some(peer) = read_lock(&hub.peers).newest(device) {
                return peer.connection_id;
            }
            tokio::task::yield_now().await;
        }
    }

    fn session(
        conn_id: &str,
        client: &Peer,
        daemon: &Peer,
        client_connection: Uuid,
        daemon_connection: Uuid,
    ) -> Session {
        Session {
            conn_id: conn_id.to_owned(),
            client_device_id: client.device_id,
            daemon_device_id: daemon.device_id,
            machine_id: daemon.machine_id.expect("a daemon peer"),
            user_id: client.user_id,
            client_connection,
            daemon_connection,
        }
    }

    async fn next_presence(rx: &mut Outbox) -> PresenceUpdate {
        loop {
            if let RelayServerEvent::Presence { presence } =
                rx.recv().await.expect("the watcher's queue is open")
            {
                return presence;
            }
        }
    }

    fn is_close(event: &RelayServerEvent, conn_id: &str) -> bool {
        matches!(event, RelayServerEvent::Frame { frame }
            if frame.kind == RelayFrameKind::Close && frame.conn_id == conn_id)
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_socket_is_dropped_after_45_seconds_and_its_sessions_close() {
        // A laptop that went to sleep leaves a half-open socket: no close, no
        // frames. The relay must notice on its own, drop it, and tell the
        // other end of every session it held.
        let state = inert_state();
        let client = authed("desktop");
        let client_device = client.device.id;
        let user = client.user.id;
        let (daemon_peer, mut daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 8);
        let daemon_connection = daemon_peer.connection_id;
        state.relay.register(daemon_peer.clone()).await;

        let started = Instant::now();
        let (mut socket, task) = spawn_peer(&state, client);
        let client_connection = connection_of(&state.relay, client_device).await;
        let client_peer = read_lock(&state.relay.peers)
            .get(client_connection)
            .cloned()
            .unwrap();
        write_lock(&state.relay.sessions).insert(
            "c1".into(),
            session(
                "c1",
                &client_peer,
                &daemon_peer,
                client_connection,
                daemon_connection,
            ),
        );
        drop(client_peer);

        assert_eq!(task.await.expect("socket task"), SocketEnd::Idle);
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_secs(45) && elapsed < Duration::from_secs(46),
            "dropped after {elapsed:?}, not 45 s"
        );
        let pings = socket
            .written()
            .into_iter()
            .filter(|message| matches!(message, Message::Ping(_)))
            .count();
        assert!(pings >= 2, "the relay sent {pings} pings in 45 s");
        assert!(
            is_close(&daemon_rx.recv().await.expect("daemon queue"), "c1"),
            "the session's other end was not told"
        );
        assert!(!state.relay.online(client_device).await);
        assert!(read_lock(&state.relay.sessions).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn any_inbound_frame_keeps_a_socket_alive() {
        let state = inert_state();
        let client = authed("desktop");
        let device = client.device.id;
        let started = Instant::now();
        let (socket, task) = spawn_peer(&state, client);
        connection_of(&state.relay, device).await;

        tokio::time::sleep(Duration::from_secs(40)).await;
        socket
            .inbound
            .unbounded_send(Ok(Message::Pong(Default::default())))
            .unwrap();
        tokio::time::sleep(Duration::from_secs(30)).await;
        assert!(
            !task.is_finished(),
            "a socket that answered 30 s ago was dropped"
        );
        assert!(state.relay.online(device).await);

        assert_eq!(task.await.expect("socket task"), SocketEnd::Idle);
        let elapsed = started.elapsed();
        assert!(
            elapsed >= Duration::from_secs(85) && elapsed < Duration::from_secs(86),
            "the deadline did not restart at the pong: {elapsed:?}"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_daemon_stays_online_until_its_replacement_finishes_the_recheck() {
        for succeeds in [true, false] {
            let state = inert_state();
            let daemon = authed("daemon");
            let (watcher, mut rx) = peer(Uuid::now_v7(), daemon.user.id, None, 16);
            state.relay.register(watcher).await;
            let (_old, mut old_task) = spawn_peer(&state, daemon.clone());
            assert!(next_presence(&mut rx).await.online);

            let hold = PublicationHold::default();
            *state.relay.recheck_hold.lock().unwrap() = Some(hold.clone());
            let (new, new_task) = spawn_peer(&state, daemon);
            hold.reached.notified().await;
            // Long enough for the released writer and its log to drain.
            assert!(
                tokio::time::timeout(Duration::from_secs(5), &mut old_task)
                    .await
                    .is_err()
            );
            assert!(rx.try_recv().is_err(), "offline during the re-check");

            state
                .relay
                .assume_credentials_live
                .store(succeeds, Ordering::Relaxed);
            hold.release.notify_one();
            assert_eq!(next_presence(&mut rx).await.online, succeeds);
            old_task.await.unwrap();
            if succeeds {
                drop(new);
                assert!(!next_presence(&mut rx).await.online);
            }
            new_task.await.unwrap();
            assert!(rx.try_recv().is_err(), "duplicate presence update");
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_recheck_fails_closed_and_releases_the_next_daemon() {
        let state = inert_state();
        let daemon = authed("daemon");
        let device = daemon.device.id;
        let (watcher, mut rx) = peer(Uuid::now_v7(), daemon.user.id, None, 16);
        state.relay.register(watcher).await;
        let (_first, first_task) = spawn_peer(&state, daemon.clone());
        assert!(next_presence(&mut rx).await.online);

        let stalled = PublicationHold::default();
        *state.relay.recheck_hold.lock().unwrap() = Some(stalled.clone());
        let (_second, second_task) = spawn_peer(&state, daemon.clone());
        stalled.reached.notified().await;
        let second = connection_of(&state.relay, device).await;
        tokio::time::sleep(Duration::from_secs(1)).await;
        let started = Instant::now();
        let (mut third, third_task) = spawn_peer(&state, daemon);
        tokio::time::sleep(Duration::from_secs(8)).await;
        assert_eq!(connection_of(&state.relay, device).await, second);
        assert!(
            rx.try_recv().is_err(),
            "unchecked socket published presence"
        );

        // Never release the second socket's database read. The third must
        // register, pass its own check and serve a frame within the bound.
        tokio::time::timeout(Duration::from_secs(2), echo(&mut third, "ready"))
            .await
            .expect("a stalled re-check blocked the next daemon");
        assert!(started.elapsed() <= Duration::from_secs(10));
        assert_ne!(connection_of(&state.relay, device).await, second);
        assert_eq!(second_task.await.unwrap(), SocketEnd::Released);
        first_task.await.unwrap();
        assert!(state.relay.online(device).await);
        drop(third);
        third_task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_quiet_daemon_goes_offline_as_of_the_last_frame_it_sent() {
        let state = inert_state();
        let daemon = authed("daemon");
        let device = daemon.device.id;
        let user = daemon.user.id;
        let machine = daemon.device.machine_id.unwrap();
        let (watcher, mut watcher_rx) = peer(Uuid::now_v7(), user, None, 16);
        state.relay.register(watcher).await;

        let before_connect = stored_now();
        let (socket, task) = spawn_peer(&state, daemon);
        let online = next_presence(&mut watcher_rx).await;
        assert!(online.online);
        assert_eq!(online.machine_id, machine.to_string());
        let since = online.online_since.expect("an online push says since when");
        assert!(since >= before_connect);
        assert_eq!(state.relay.machine_online_since(machine).await, Some(since));
        assert_eq!(connection_of(&state.relay, device).await, {
            state.relay.link(device).await.unwrap().connection_id
        });

        tokio::time::sleep(Duration::from_secs(10)).await;
        let before = stored_now();
        socket
            .inbound
            .unbounded_send(Ok(Message::Pong(Default::default())))
            .unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        let after = Utc::now();

        assert_eq!(task.await.expect("socket task"), SocketEnd::Idle);
        let offline = next_presence(&mut watcher_rx).await;
        assert!(!offline.online);
        assert_eq!(offline.online_since, None);
        let last = offline
            .last_seen_at
            .expect("an offline push says since when");
        assert!(
            last >= before && last <= after,
            "offline since {last}, but the last frame arrived between {before} and {after}"
        );
        assert!(!state.relay.machine_online(machine).await);
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_peer_loses_frames_never_its_session() {
        let hub = RelayHub::new();
        let user = Uuid::now_v7();
        let (mut daemon_peer, _) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 1024);
        // A 64 KiB budget, read by nobody.
        let (small, mut daemon_rx) = outbox(MIN_QUEUE_BYTES, 1024);
        daemon_peer.tx = small;
        let (client_peer, mut client_rx) = peer(Uuid::now_v7(), user, None, 8);
        let (client_connection, daemon_connection) =
            (client_peer.connection_id, daemon_peer.connection_id);
        hub.register(daemon_peer.clone()).await;
        hub.register(client_peer.clone()).await;
        hub.open(
            session(
                "c1",
                &client_peer,
                &daemon_peer,
                client_connection,
                daemon_connection,
            ),
            RelayFrame::open("c1", daemon_peer.machine_id.unwrap().to_string()),
        )
        .await
        .unwrap();
        daemon_rx.recv().await.expect("the open");

        // Twenty 16 KiB frames overflow the 64 KiB budget many times over.
        let started = Instant::now();
        for _ in 0..20 {
            hub.route(
                client_connection,
                RelayFrame::data("c1", vec![7; 16 * 1024]),
            )
            .await
            .expect("a slow peer is never an error for the sender");
        }
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "routing waited on a slow peer"
        );
        assert!(
            hub.dropped_frames() >= 17,
            "{} dropped",
            hub.dropped_frames()
        );
        assert!(daemon_rx.budget().queued() <= MIN_QUEUE_BYTES);
        assert!(
            read_lock(&hub.sessions).contains_key("c1"),
            "backpressure ended the session"
        );
        assert!(
            client_rx.try_recv().is_err(),
            "the sender was told something about a dropped frame"
        );

        // The daemon catches up; the very next frame is taken.
        let mut delivered = 0;
        while daemon_rx.try_recv().is_ok() {
            delivered += 1;
        }
        assert!(delivered >= 1);
        assert_eq!(daemon_rx.budget().queued(), 0);
        hub.route(client_connection, RelayFrame::data("c1", b"after".to_vec()))
            .await
            .unwrap();
        match daemon_rx.recv().await.expect("daemon queue") {
            RelayServerEvent::Frame { frame } => assert_eq!(frame.payload, b"after"),
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_slow_tab_never_delays_the_daemons_frames_to_another() {
        // A daemon serves two tabs. Tab A stopped reading; tab B is healthy.
        // The daemon's read loop routes to both and must never wait on A, or
        // B's probe replies would miss a 1 s path timeout.
        let hub = RelayHub::new();
        let user = Uuid::now_v7();
        let device = Uuid::now_v7();
        let (daemon_peer, _daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 64);
        let (mut tab_a, _a_rx) = peer(device, user, None, 64);
        let (slow, _slow_rx) = outbox(MIN_QUEUE_BYTES, 4);
        tab_a.tx = slow;
        let (tab_b, mut b_rx) = peer(device, user, None, 1024);
        let d = daemon_peer.connection_id;
        hub.register(daemon_peer.clone()).await;
        hub.register(tab_a.clone()).await;
        hub.register(tab_b.clone()).await;
        write_lock(&hub.sessions).insert(
            "ca".into(),
            session("ca", &tab_a, &daemon_peer, tab_a.connection_id, d),
        );
        write_lock(&hub.sessions).insert(
            "cb".into(),
            session("cb", &tab_b, &daemon_peer, tab_b.connection_id, d),
        );

        let started = Instant::now();
        for n in 0..200u32 {
            hub.route(d, RelayFrame::data("ca", vec![1; 8 * 1024]))
                .await
                .unwrap();
            hub.route(d, RelayFrame::data("cb", n.to_be_bytes().to_vec()))
                .await
                .unwrap();
        }
        assert_eq!(started.elapsed(), Duration::ZERO, "the shared loop waited");
        for n in 0..200u32 {
            match b_rx.try_recv().expect("every frame for the healthy tab") {
                RelayServerEvent::Frame { frame } => {
                    assert_eq!(frame.payload, n.to_be_bytes());
                }
                other => panic!("unexpected event: {other:?}"),
            }
        }
        assert!(hub.dropped_frames() >= 196);
        assert_eq!(read_lock(&hub.sessions).len(), 2);
    }
    #[tokio::test(start_paused = true)]
    async fn a_full_event_cap_drops_data_without_ending_the_session() {
        // A small event cap fills before the byte budget does.
        let hub = RelayHub::new();
        let user = Uuid::now_v7();
        let (daemon_peer, mut daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 1);
        let (client_peer, _client_rx) = peer(Uuid::now_v7(), user, None, 8);
        let (client_connection, daemon_connection) =
            (client_peer.connection_id, daemon_peer.connection_id);
        hub.register(daemon_peer.clone()).await;
        hub.register(client_peer.clone()).await;
        write_lock(&hub.sessions).insert(
            "c1".into(),
            session(
                "c1",
                &client_peer,
                &daemon_peer,
                client_connection,
                daemon_connection,
            ),
        );
        for _ in 0..3 {
            hub.route(client_connection, RelayFrame::data("c1", b"x".to_vec()))
                .await
                .expect("never an error");
        }
        assert_eq!(hub.dropped_frames(), 2);
        assert!(read_lock(&hub.sessions).contains_key("c1"));
        daemon_rx.recv().await.unwrap();
        assert_eq!(
            daemon_rx.budget().queued_events(),
            0,
            "a dropped frame kept its room"
        );
    }

    #[tokio::test]
    async fn a_refused_open_and_a_partners_close_get_through_a_saturated_data_lane() {
        let state = inert_state();
        let client = authed("desktop");
        let user = client.user.id;
        let (mut client_peer, _) = peer(client.device.id, user, None, 1);
        let (full, mut client_rx) = outbox(MIN_QUEUE_BYTES, 1);
        client_peer.tx = full;
        let connection = client_peer.connection_id;
        state.relay.register(client_peer.clone()).await;
        let (daemon_peer, _daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 8);
        state.relay.register(daemon_peer.clone()).await;
        // Saturate the client's data lane.
        assert_eq!(
            client_peer.tx.try_send(RelayServerEvent::Frame {
                frame: RelayFrame::data("old", vec![0; 10]),
            }),
            Enqueued::Queued
        );
        assert_eq!(
            client_peer.tx.try_send(RelayServerEvent::Frame {
                frame: RelayFrame::data("old", vec![0; 10]),
            }),
            Enqueued::Dropped
        );

        // A refused open still reaches the client under its conn_id.
        let open = RelayFrame {
            conn_id: "c-open".into(),
            kind: RelayFrameKind::Open,
            payload: b"not json".to_vec(),
        };
        let (log_tx, _log_rx) = mpsc::channel(RELAY_LOG_QUEUE_CAPACITY);
        let mut work = SocketWork::new(&client, log_tx);
        handle_text(
            &state,
            &client,
            connection,
            &mut work,
            &serde_json::to_string(&open).unwrap(),
        )
        .await;
        // And so does the close for a session whose other end went away.
        let gone = session(
            "c-gone",
            &client_peer,
            &daemon_peer,
            connection,
            daemon_peer.connection_id,
        );
        state
            .relay
            .close_partners(daemon_peer.connection_id, vec![gone])
            .await;

        let mut seen = Vec::new();
        while let Ok(event) = client_rx.try_recv() {
            seen.push(match event {
                RelayServerEvent::Error { conn_id, error } => {
                    format!("error:{}:{}", conn_id.unwrap_or_default(), error.code)
                }
                RelayServerEvent::Frame { frame } => format!("{:?}:{}", frame.kind, frame.conn_id),
                other => format!("{other:?}"),
            });
        }
        assert_eq!(
            seen,
            ["error:c-open:open_invalid", "Data:old", "Close:c-gone"]
        );
    }
    #[tokio::test]
    async fn only_a_gone_peer_ends_a_session() {
        let hub = RelayHub::new();
        let user = Uuid::now_v7();
        let (daemon_peer, daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 8);
        let (client_peer, _client_rx) = peer(Uuid::now_v7(), user, None, 8);
        let (client_connection, daemon_connection) =
            (client_peer.connection_id, daemon_peer.connection_id);
        hub.register(daemon_peer.clone()).await;
        hub.register(client_peer.clone()).await;
        write_lock(&hub.sessions).insert(
            "c1".into(),
            session(
                "c1",
                &client_peer,
                &daemon_peer,
                client_connection,
                daemon_connection,
            ),
        );
        // The daemon's socket is gone but its cleanup has not run yet.
        drop(daemon_rx);
        let error = hub
            .route(client_connection, RelayFrame::data("c1", b"x".to_vec()))
            .await
            .unwrap_err();
        assert_eq!(error.body().code, "peer_offline");
        assert!(!read_lock(&hub.sessions).contains_key("c1"));
    }

    #[tokio::test]
    async fn an_open_to_a_daemon_socket_that_is_gone_answers_daemon_offline() {
        let hub = RelayHub::new();
        let user = Uuid::now_v7();
        let (daemon_peer, daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 8);
        let (client_peer, _client_rx) = peer(Uuid::now_v7(), user, None, 8);
        hub.register(daemon_peer.clone()).await;
        hub.register(client_peer.clone()).await;
        drop(daemon_rx);
        let error = hub
            .open(
                session(
                    "c1",
                    &client_peer,
                    &daemon_peer,
                    client_peer.connection_id,
                    daemon_peer.connection_id,
                ),
                RelayFrame::open("c1", daemon_peer.machine_id.unwrap().to_string()),
            )
            .await
            .unwrap_err();
        assert_eq!(error.body().code, "daemon_offline");
        assert!(
            read_lock(&hub.sessions).is_empty(),
            "a failed open was kept"
        );
    }

    #[test]
    fn each_socket_gets_data_frames_in_the_form_it_asked_for() {
        let data = RelayFrame::data("c1", vec![1, 2, 3]);
        let event = RelayServerEvent::Frame {
            frame: data.clone(),
        };
        match encode_event(&event, true) {
            Some(Message::Binary(bytes)) => {
                assert_eq!(RelayFrame::decode_binary(&bytes).unwrap(), data);
            }
            other => panic!("expected a binary data frame, got {other:?}"),
        }
        match encode_event(&event, false) {
            Some(Message::Text(text)) => {
                assert_eq!(
                    serde_json::from_str::<RelayServerEvent>(text.as_str()).unwrap(),
                    event
                );
            }
            other => panic!("expected JSON, got {other:?}"),
        }
        // Everything but data stays JSON, binary socket or not.
        for event in [
            RelayServerEvent::Frame {
                frame: RelayFrame::close("c1"),
            },
            RelayServerEvent::Frame {
                frame: RelayFrame::open("c1", "m1"),
            },
        ] {
            assert!(matches!(encode_event(&event, true), Some(Message::Text(_))));
        }
    }

    #[tokio::test]
    async fn a_binary_data_frame_is_routed_like_its_json_form() {
        let state = inert_state();
        let client = authed("desktop");
        let user = client.user.id;
        let (client_peer, mut client_rx) = peer(client.device.id, user, None, 8);
        let (daemon_peer, mut daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 8);
        let (c, d) = (client_peer.connection_id, daemon_peer.connection_id);
        state.relay.register(daemon_peer.clone()).await;
        state.relay.register(client_peer.clone()).await;
        let machine = daemon_peer.machine_id.unwrap().to_string();
        state
            .relay
            .open(
                session("cbin", &client_peer, &daemon_peer, c, d),
                RelayFrame::open("cbin", machine),
            )
            .await
            .unwrap();
        daemon_rx.recv().await.expect("the open");
        let (log_tx, _log_rx) = mpsc::channel(RELAY_LOG_QUEUE_CAPACITY);
        let mut work = SocketWork::new(&client, log_tx);

        let frame = RelayFrame::data("cbin", b"noise packet".to_vec());
        handle_binary(
            &state,
            &client,
            c,
            &mut work,
            &frame.encode_binary().unwrap(),
        )
        .await;
        match daemon_rx.recv().await.expect("the data") {
            RelayServerEvent::Frame { frame: got } => assert_eq!(got, frame),
            other => panic!("unexpected event: {other:?}"),
        }

        // Anything else in binary is refused, unechoed, and routes nothing.
        handle_binary(&state, &client, c, &mut work, &[9, 1, b'x']).await;
        match client_rx.recv().await.expect("an answer") {
            RelayServerEvent::Error { conn_id, error } => {
                assert_eq!(conn_id, None);
                assert_eq!(error.code, "invalid_frame");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        // A session this socket is not part of stays refused in binary too.
        let foreign = RelayFrame::data("nobody", b"x".to_vec());
        handle_binary(
            &state,
            &client,
            c,
            &mut work,
            &foreign.encode_binary().unwrap(),
        )
        .await;
        match client_rx.recv().await.expect("an answer") {
            RelayServerEvent::Error { error, .. } => assert_eq!(error.code, "session_not_found"),
            other => panic!("unexpected event: {other:?}"),
        }
        assert!(daemon_rx.try_recv().is_err());
    }

    #[tokio::test]
    async fn a_binary_socket_speaks_binary_data_while_its_older_partner_keeps_json() {
        let state = inert_state();
        let daemon = authed("daemon");
        let user = daemon.user.id;
        let daemon_device = daemon.device.id;
        let machine = daemon.device.machine_id.unwrap();
        // An older client: whatever reaches its queue its writer puts in JSON.
        let (client_peer, mut client_rx) = peer(Uuid::now_v7(), user, None, 16);
        let client_connection = client_peer.connection_id;
        state.relay.register(client_peer.clone()).await;
        let (mut socket, task) = spawn_peer_framed(&state, daemon, true);
        let daemon_connection = connection_of(&state.relay, daemon_device).await;
        let daemon_peer = read_lock(&state.relay.peers)
            .newest(daemon_device)
            .cloned()
            .expect("the daemon registered");
        state
            .relay
            .open(
                session(
                    "cmix",
                    &client_peer,
                    &daemon_peer,
                    client_connection,
                    daemon_connection,
                ),
                RelayFrame::open("cmix", machine.to_string()),
            )
            .await
            .unwrap();

        // The client's data reaches the daemon's socket as a binary message.
        state
            .relay
            .route(
                client_connection,
                RelayFrame::data("cmix", b"to daemon".to_vec()),
            )
            .await
            .unwrap();
        let received = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let Message::Binary(bytes) = socket.outbound.next().await.expect("socket open") {
                    break RelayFrame::decode_binary(&bytes).unwrap();
                }
            }
        })
        .await
        .expect("a binary frame in time");
        assert_eq!(received, RelayFrame::data("cmix", b"to daemon".to_vec()));

        // The daemon's binary data reaches the client as an ordinary frame.
        socket
            .inbound
            .unbounded_send(Ok(Message::Binary(
                RelayFrame::data("cmix", b"to client".to_vec())
                    .encode_binary()
                    .unwrap()
                    .into(),
            )))
            .unwrap();
        let back = tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                if let RelayServerEvent::Frame { frame } =
                    client_rx.recv().await.expect("queue open")
                    && frame.kind == RelayFrameKind::Data
                {
                    break frame;
                }
            }
        })
        .await
        .expect("the client's frame in time");
        assert_eq!(back, RelayFrame::data("cmix", b"to client".to_vec()));
        task.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn the_writer_puts_data_in_binary_only_for_a_socket_that_asked() {
        for binary in [true, false] {
            let (tx, queues) = outbox(1 << 20, 8);
            assert_eq!(tx.try_send(data_event(1)), Enqueued::Queued);
            let (sink, mut written) = futures::channel::mpsc::unbounded();
            let (_stop, shutdown) = watch::channel(None);
            let writer = tokio::spawn(write_loop(
                sink,
                queues.with_binary_data(binary),
                Duration::from_secs(15),
                shutdown,
                no_end(),
            ));
            let message = written.next().await.expect("the writer wrote");
            if binary {
                assert!(matches!(message, Message::Binary(_)), "{message:?}");
            } else {
                assert!(matches!(message, Message::Text(_)), "{message:?}");
            }
            writer.abort();
        }
    }

    #[tokio::test]
    async fn a_refused_open_is_answered_under_its_conn_id() {
        let state = inert_state();
        let client = authed("desktop");
        let (client_peer, mut rx) = peer(client.device.id, client.user.id, None, 8);
        let connection = client_peer.connection_id;
        state.relay.register(client_peer).await;
        let open = RelayFrame {
            conn_id: "c-open".into(),
            kind: RelayFrameKind::Open,
            payload: b"not json".to_vec(),
        };
        let (log_tx, _log_rx) = mpsc::channel(RELAY_LOG_QUEUE_CAPACITY);
        let mut work = SocketWork::new(&client, log_tx);
        handle_text(
            &state,
            &client,
            connection,
            &mut work,
            &serde_json::to_string(&open).unwrap(),
        )
        .await;
        match rx.recv().await.expect("an answer") {
            RelayServerEvent::Error { conn_id, error } => {
                assert_eq!(conn_id.as_deref(), Some("c-open"));
                assert_eq!(error.code, "open_invalid");
            }
            other => panic!("unexpected event: {other:?}"),
        }
        // Other refusals stay unscoped: they end no session.
        handle_text(&state, &client, connection, &mut work, "{ not a frame").await;
        assert!(matches!(
            rx.recv().await.expect("an answer"),
            RelayServerEvent::Error { conn_id: None, .. }
        ));
    }

    /// Holds every open authorisation of `state`'s relay until dropped.
    async fn hold_open_authorisations(state: &AppState) -> tokio::sync::OwnedSemaphorePermit {
        let permits = Arc::clone(state.relay.open_authorisations());
        let all = permits.available_permits() as u32;
        permits.acquire_many_owned(all).await.unwrap()
    }

    /// Feeds one frame to `handle_text` as the socket's read loop would.
    async fn feed(
        state: &AppState,
        authed: &Authenticated,
        connection: Uuid,
        work: &mut SocketWork,
        frame: RelayFrame,
    ) {
        handle_text(
            state,
            authed,
            connection,
            work,
            &serde_json::to_string(&frame).unwrap(),
        )
        .await;
    }

    /// The errors waiting in `rx`, as `conn_id:code`.
    fn errors_in(rx: &mut Outbox) -> Vec<String> {
        let mut seen = Vec::new();
        while let Ok(event) = rx.try_recv() {
            if let RelayServerEvent::Error { conn_id, error } = event {
                seen.push(format!("{}:{}", conn_id.unwrap_or_default(), error.code));
            }
        }
        seen
    }

    #[tokio::test]
    async fn opens_waiting_for_authorisation_are_bounded_per_socket_and_hold_bounded_data() {
        let state = inert_state();
        let client = authed("desktop");
        let (client_peer, mut rx) = peer(client.device.id, client.user.id, None, 256);
        let connection = client_peer.connection_id;
        state.relay.register(client_peer).await;
        let (log_tx, _log_rx) = mpsc::channel(RELAY_LOG_QUEUE_CAPACITY);
        let mut work = SocketWork::new(&client, log_tx);
        let held = hold_open_authorisations(&state).await;
        let machine = Uuid::now_v7().to_string();

        for n in 0..MAX_PENDING_OPENS {
            feed(
                &state,
                &client,
                connection,
                &mut work,
                RelayFrame::open(format!("c{n}"), machine.clone()),
            )
            .await;
        }
        feed(
            &state,
            &client,
            connection,
            &mut work,
            RelayFrame::open("one-more", machine.clone()),
        )
        .await;
        assert_eq!(errors_in(&mut rx), ["one-more:relay_backpressure"]);

        // One opening session holds at most PENDING_OPEN_BYTES (counted as
        // the outbox counts a frame, about 87 KiB each here).
        let chunk = 64 * 1024;
        for _ in 0..3 {
            feed(
                &state,
                &client,
                connection,
                &mut work,
                RelayFrame::data("c0", vec![7; chunk]),
            )
            .await;
        }
        {
            let pending = pending_opens(&work.pending);
            let c0 = &pending.opens["c0"].current;
            assert_eq!(c0.frames.len(), 2, "the third frame was not dropped");
            assert!(c0.bytes <= PENDING_OPEN_BYTES);
        }
        // All of a socket's opening sessions hold at most
        // PENDING_SOCKET_BYTES together.
        for n in 1..MAX_PENDING_OPENS {
            for _ in 0..2 {
                feed(
                    &state,
                    &client,
                    connection,
                    &mut work,
                    RelayFrame::data(format!("c{n}"), vec![7; chunk]),
                )
                .await;
            }
        }
        {
            let pending = pending_opens(&work.pending);
            let held_bytes: usize = pending
                .opens
                .values()
                .map(|entry| entry.current.bytes)
                .sum();
            assert_eq!(pending.bytes, held_bytes);
            assert!(pending.bytes <= PENDING_SOCKET_BYTES, "{}", pending.bytes);
            assert!(
                pending.bytes + frame_cost(&RelayFrame::data("c9", vec![7; chunk]))
                    > PENDING_SOCKET_BYTES
            );
        }
        assert!(
            errors_in(&mut rx).is_empty(),
            "a dropped data frame was answered"
        );

        // Once let through, every open fails on the absent database; what
        // they held goes with them.
        drop(held);
        while work.opens.join_next().await.is_some() {}
        let pending = pending_opens(&work.pending);
        assert!(pending.opens.is_empty());
        assert_eq!(pending.bytes, 0);
        drop(pending);
        assert_eq!(errors_in(&mut rx).len(), MAX_PENDING_OPENS);
    }

    #[tokio::test]
    async fn a_reopen_after_a_close_waits_behind_the_open_still_authorising() {
        // ADR-089 lets a peer reuse a closed conn_id. Open, data, close,
        // open again on one id, all before the first open is answered: the
        // second open and its data wait their turn instead of being refused.
        let state = inert_state();
        let client = authed("desktop");
        let (client_peer, mut rx) = peer(client.device.id, client.user.id, None, 64);
        let connection = client_peer.connection_id;
        state.relay.register(client_peer).await;
        let (log_tx, _log_rx) = mpsc::channel(RELAY_LOG_QUEUE_CAPACITY);
        let mut work = SocketWork::new(&client, log_tx);
        let held = hold_open_authorisations(&state).await;
        let machine = Uuid::now_v7().to_string();

        for frame in [
            RelayFrame::open("c", machine.clone()),
            RelayFrame::data("c", vec![1]),
            RelayFrame::close("c"),
            RelayFrame::data("c", vec![9]),
            RelayFrame::open("c", machine.clone()),
            RelayFrame::data("c", vec![2]),
        ] {
            feed(&state, &client, connection, &mut work, frame).await;
        }
        assert!(errors_in(&mut rx).is_empty(), "the reopen was refused");
        {
            let pending = pending_opens(&work.pending);
            let entry = &pending.opens["c"];
            assert_eq!(
                entry.current.frames.len(),
                1,
                "data after the close was kept"
            );
            assert_eq!(entry.current.frames[0].payload, [1]);
            assert!(entry.current.close);
            let next = entry.next.as_ref().expect("the reopen waits");
            assert_eq!(next.frames.len(), 1);
            assert_eq!(next.frames[0].payload, [2]);
            assert!(!next.close);
        }
        // One successor at most: a third open while both wait is refused.
        feed(
            &state,
            &client,
            connection,
            &mut work,
            RelayFrame::open("c", machine.clone()),
        )
        .await;
        assert_eq!(errors_in(&mut rx), ["c:conn_id_in_use"]);

        // Both opens are then answered, the first one first.
        drop(held);
        while work.opens.join_next().await.is_some() {}
        let errors = errors_in(&mut rx);
        assert_eq!(errors.len(), 2, "{errors:?}");
        assert!(errors.iter().all(|error| error.starts_with("c:")));
        let pending = pending_opens(&work.pending);
        assert!(pending.opens.is_empty());
        assert_eq!(pending.bytes, 0);
    }

    #[tokio::test(start_paused = true)]
    async fn open_authorisations_are_bounded_relay_wide() {
        // The relay takes at most half its pool for opens, and an open that
        // waits too long for a turn is refused as backpressure.
        assert_eq!(
            RelayHub::with_open_authorisations(16 / 2)
                .open_authorisations()
                .available_permits(),
            8
        );
        assert_eq!(
            RelayHub::with_open_authorisations(0)
                .open_authorisations()
                .available_permits(),
            1
        );

        let state = inert_state();
        let client = authed("desktop");
        let (client_peer, mut rx) = peer(client.device.id, client.user.id, None, 64);
        let connection = client_peer.connection_id;
        state.relay.register(client_peer).await;
        let (log_tx, _log_rx) = mpsc::channel(RELAY_LOG_QUEUE_CAPACITY);
        let mut work = SocketWork::new(&client, log_tx);
        let machine = Uuid::now_v7().to_string();

        let held = hold_open_authorisations(&state).await;
        feed(
            &state,
            &client,
            connection,
            &mut work,
            RelayFrame::open("late", machine.clone()),
        )
        .await;
        tokio::time::sleep(OPEN_PERMIT_WAIT + Duration::from_millis(1)).await;
        while work.opens.join_next().await.is_some() {}
        assert_eq!(errors_in(&mut rx), ["late:relay_backpressure"]);

        // An open held behind the limit runs once a turn is free: it reaches
        // the (absent) database only then.
        feed(
            &state,
            &client,
            connection,
            &mut work,
            RelayFrame::open("waits", machine.clone()),
        )
        .await;
        tokio::time::sleep(OPEN_PERMIT_WAIT / 2).await;
        assert!(errors_in(&mut rx).is_empty(), "the open ran without a turn");
        drop(held);
        while work.opens.join_next().await.is_some() {}
        let errors = errors_in(&mut rx);
        assert_eq!(errors.len(), 1);
        assert!(errors[0].starts_with("waits:"));
        assert_ne!(errors[0], "waits:relay_backpressure");
    }

    #[tokio::test]
    async fn oversized_open_and_hello_payloads_are_refused() {
        let state = inert_state();
        let daemon = authed("daemon");
        let (daemon_peer, mut rx) = peer(
            daemon.device.id,
            daemon.user.id,
            daemon.device.machine_id,
            64,
        );
        let connection = daemon_peer.connection_id;
        state.relay.register(daemon_peer).await;
        let (log_tx, _log_rx) = mpsc::channel(RELAY_LOG_QUEUE_CAPACITY);
        let mut work = SocketWork::new(&daemon, log_tx);
        let mut open =
            RelayFrame::open_service("big", Uuid::now_v7().to_string(), RelayService::SecureMcp);
        open.payload
            .extend(std::iter::repeat_n(b' ', OPEN_PAYLOAD_BYTES));
        feed(&state, &daemon, connection, &mut work, open).await;
        let hello = RelayFrame {
            conn_id: String::new(),
            kind: RelayFrameKind::Hello,
            payload: vec![b' '; HELLO_PAYLOAD_BYTES + 1],
        };
        feed(&state, &daemon, connection, &mut work, hello).await;
        assert_eq!(errors_in(&mut rx), ["big:open_invalid", ":hello_too_large"]);
        assert!(pending_opens(&work.pending).opens.is_empty());
    }

    #[tokio::test]
    async fn a_payload_over_the_frame_limit_is_refused() {
        let state = inert_state_with(|config| config.relay_max_frame_bytes = 8);
        let client = authed("desktop");
        let (client_peer, mut rx) = peer(client.device.id, client.user.id, None, 8);
        let connection = client_peer.connection_id;
        state.relay.register(client_peer).await;
        let frame = RelayFrame::data("c1", vec![0; 9]);
        let (log_tx, _log_rx) = mpsc::channel(RELAY_LOG_QUEUE_CAPACITY);
        let mut work = SocketWork::new(&client, log_tx);
        handle_text(
            &state,
            &client,
            connection,
            &mut work,
            &serde_json::to_string(&frame).unwrap(),
        )
        .await;
        match rx.recv().await.expect("an answer") {
            RelayServerEvent::Error { conn_id, error } => {
                assert_eq!(conn_id, None);
                assert_eq!(error.code, "frame_too_large");
            }
            other => panic!("unexpected event: {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_message_over_the_limit_closes_the_socket() {
        use futures::{SinkExt as _, StreamExt as _};
        use tokio_tungstenite::tungstenite::Message as Client;

        let app = axum::Router::new().route(
            "/ws",
            axum::routing::get(|ws: WebSocketUpgrade| async move {
                limit_upgrade(ws, 1024).on_upgrade(|mut socket| async move {
                    while let Some(Ok(message)) = socket.recv().await {
                        if let Message::Text(text) = message {
                            let _ = socket.send(Message::Text(text)).await;
                        }
                    }
                })
            }),
        );
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });
        let (mut socket, _) = tokio_tungstenite::connect_async(format!("ws://{address}/ws"))
            .await
            .unwrap();

        socket.send(Client::Text("hi".into())).await.unwrap();
        assert_eq!(
            socket.next().await.unwrap().unwrap(),
            Client::Text("hi".into())
        );

        let too_big = "x".repeat(max_message_bytes(1024) + 1);
        let _ = socket.send(Client::Text(too_big.into())).await;
        let ended = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                match socket.next().await {
                    None | Some(Err(_)) | Some(Ok(Client::Close(_))) => return,
                    Some(Ok(_)) => {}
                }
            }
        })
        .await;
        assert!(ended.is_ok(), "an oversized message was accepted");
    }

    #[test]
    fn a_restart_spreads_out_only_as_many_daemons_as_need_it() {
        assert_eq!(restart_spread(0), 0);
        assert_eq!(restart_spread(150), 0);
        assert_eq!(restart_spread(2_000), 10);
        assert_eq!(restart_spread(10_000), 50);
        assert_eq!(restart_spread(1_000_000), 60);
        let Message::Close(Some(close)) = restart_close(50) else {
            panic!("a close frame");
        };
        assert_eq!(close.code, rein_protocol::RELAY_RESTART_CLOSE_CODE);
        assert_eq!(close.reason.as_str(), "relay_restarting spread=50");
    }

    #[tokio::test(start_paused = true)]
    async fn a_restart_closes_every_socket_with_1012() {
        let state = inert_state();
        let desktop = authed("desktop");
        let daemon = authed("daemon");
        let devices = [desktop.device.id, daemon.device.id];
        let (mut first, first_task) = spawn_peer(&state, desktop);
        let (mut second, second_task) = spawn_peer(&state, daemon);
        for device in devices {
            connection_of(&state.relay, device).await;
        }

        state.relay.begin_shutdown();
        for (socket, task) in [(&mut first, first_task), (&mut second, second_task)] {
            assert_eq!(task.await.expect("socket task"), SocketEnd::Restarting);
            let close = socket
                .written()
                .into_iter()
                .find_map(|message| match message {
                    Message::Close(frame) => frame,
                    _ => None,
                })
                .expect("a close frame");
            assert_eq!(close.code, rein_protocol::RELAY_RESTART_CLOSE_CODE);
            assert_eq!(close.code, 1012);
            assert_eq!(close.reason.as_str(), "relay_restarting");
        }
        for device in devices {
            assert!(!state.relay.online(device).await);
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_stopping_relay_waits_for_its_sockets_then_exits() {
        let state = inert_state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let socket = state.relay.track_socket();
        let (stop, stopped) = oneshot::channel::<()>();
        let server = tokio::spawn(crate::serve_until(listener, state.clone(), async {
            let _ = stopped.await;
        }));
        stop.send(()).unwrap();
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert!(state.relay.shutting_down());
        assert!(!server.is_finished(), "exited with a socket still open");
        let started = Instant::now();
        drop(socket);
        tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .expect("the drain finished once the socket closed")
            .unwrap()
            .unwrap();
        assert!(started.elapsed() < Duration::from_secs(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_drain_gives_up_after_ten_seconds() {
        let state = inert_state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let _stuck = state.relay.track_socket();
        let started = Instant::now();
        crate::serve_until(listener, state.clone(), async {})
            .await
            .unwrap();
        let took = started.elapsed();
        assert!(
            took >= DRAIN_TIMEOUT && took < DRAIN_TIMEOUT + Duration::from_secs(1),
            "the drain took {took:?}"
        );
    }

    #[tokio::test]
    async fn a_draining_relay_refuses_new_sockets_with_relay_restarting() {
        let state = inert_state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let app = crate::router(state.clone())
            .into_make_service_with_connect_info::<std::net::SocketAddr>();
        tokio::spawn(async move { axum::serve(listener, app).await.ok() });
        state.relay.begin_shutdown();
        let refused = tokio_tungstenite::connect_async(format!("ws://{address}/relay"))
            .await
            .expect_err("a draining relay took a socket");
        match refused {
            tokio_tungstenite::tungstenite::Error::Http(response) => {
                assert_eq!(response.status(), 503);
                let body = String::from_utf8_lossy(response.body().as_deref().unwrap_or_default())
                    .to_string();
                assert!(body.contains("relay_restarting"), "{body}");
            }
            other => panic!("unexpected error: {other:?}"),
        }
    }

    #[tokio::test]
    async fn two_sockets_of_one_device_both_work_and_never_cross() {
        // Two browser tabs on one profile are one device with two sockets.
        let hub = RelayHub::new();
        let user = Uuid::now_v7();
        let device = Uuid::now_v7();
        let (daemon_peer, mut daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 8);
        let (tab_a, mut a_rx) = peer(device, user, None, 8);
        let (tab_b, mut b_rx) = peer(device, user, None, 8);
        let (a, b, d) = (
            tab_a.connection_id,
            tab_b.connection_id,
            daemon_peer.connection_id,
        );
        hub.register(daemon_peer.clone()).await;
        hub.register(tab_a.clone()).await;
        hub.register(tab_b.clone()).await;
        assert!(!a_rx.is_closed(), "the second tab evicted the first");
        assert_eq!(hub.sockets_of(device).await, 2);

        let machine = daemon_peer.machine_id.unwrap().to_string();
        hub.open(
            session("ca", &tab_a, &daemon_peer, a, d),
            RelayFrame::open("ca", machine.clone()),
        )
        .await
        .unwrap();
        hub.open(
            session("cb", &tab_b, &daemon_peer, b, d),
            RelayFrame::open("cb", machine),
        )
        .await
        .unwrap();
        daemon_rx.recv().await.unwrap();
        daemon_rx.recv().await.unwrap();

        hub.route(d, RelayFrame::data("ca", b"to a".to_vec()))
            .await
            .unwrap();
        hub.route(d, RelayFrame::data("cb", b"to b".to_vec()))
            .await
            .unwrap();
        assert!(matches!(a_rx.recv().await.unwrap(),
            RelayServerEvent::Frame { frame } if frame.payload == b"to a"));
        assert!(matches!(b_rx.recv().await.unwrap(),
            RelayServerEvent::Frame { frame } if frame.payload == b"to b"));
        assert!(a_rx.try_recv().is_err() && b_rx.try_recv().is_err());

        // A tab cannot speak for the other tab's session.
        let error = hub
            .route(a, RelayFrame::data("cb", b"x".to_vec()))
            .await
            .unwrap_err();
        assert_eq!(error.body().code, "session_forbidden");

        // Closing one tab ends only its own session.
        let closed = hub.unregister(device, a).await;
        assert!(closed.live);
        assert_eq!(closed.sessions.len(), 1);
        assert_eq!(closed.sessions[0].conn_id, "ca");
        assert!(hub.online(device).await);
        hub.route(d, RelayFrame::data("cb", b"still".to_vec()))
            .await
            .unwrap();
        assert!(matches!(b_rx.recv().await.unwrap(),
            RelayServerEvent::Frame { frame } if frame.payload == b"still"));
    }

    #[tokio::test]
    async fn a_device_keeps_a_bounded_number_of_sockets() {
        let hub = RelayHub::new();
        let (user, device) = (Uuid::now_v7(), Uuid::now_v7());
        let mut queues = Vec::new();
        for _ in 0..=MAX_CLIENT_SOCKETS_PER_DEVICE {
            let (tab, rx) = peer(device, user, None, 1);
            hub.register(tab).await;
            queues.push(rx);
        }
        assert_eq!(hub.sockets_of(device).await, MAX_CLIENT_SOCKETS_PER_DEVICE);
        assert!(queues[0].is_closed(), "the oldest socket was kept");
        assert!(queues[1..].iter().all(|rx| !rx.is_closed()));
    }

    #[tokio::test]
    async fn a_daemon_keeps_one_socket() {
        let hub = RelayHub::new();
        let (user, device, machine) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        let (first, first_rx) = peer(device, user, Some(machine), 1);
        let (second, second_rx) = peer(device, user, Some(machine), 1);
        hub.register(first).await;
        hub.register(second.clone()).await;
        assert!(first_rx.is_closed(), "the older daemon socket was kept");
        assert!(!second_rx.is_closed());
        assert_eq!(hub.sockets_of(device).await, 1);
        assert_eq!(
            hub.link(device).await.unwrap().connection_id,
            second.connection_id
        );
    }

    // ---- council round 1: writer priority, idle start, heartbeat, guests ----

    /// A sink whose peer never reads: no write ever completes.
    struct StalledSink;

    impl Sink<Message> for StalledSink {
        type Error = std::convert::Infallible;

        fn poll_ready(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::result::Result<(), Self::Error>> {
            std::task::Poll::Pending
        }

        fn start_send(
            self: std::pin::Pin<&mut Self>,
            _: Message,
        ) -> std::result::Result<(), Self::Error> {
            Ok(())
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::result::Result<(), Self::Error>> {
            std::task::Poll::Pending
        }

        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::result::Result<(), Self::Error>> {
            std::task::Poll::Pending
        }
    }

    fn data_event(n: u32) -> RelayServerEvent {
        RelayServerEvent::Frame {
            frame: RelayFrame::data("c", n.to_be_bytes().to_vec()),
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_due_ping_goes_out_even_while_the_queue_never_empties() {
        const QUEUED: u32 = 20_000;
        let (tx, queues) = outbox(1 << 30, QUEUED as usize);
        for n in 0..QUEUED {
            assert_eq!(tx.try_send(data_event(n)), Enqueued::Queued);
        }
        let (sink, mut written) = futures::channel::mpsc::unbounded();
        let (_stop, shutdown) = watch::channel(None);
        let writer = tokio::spawn(write_loop(
            sink,
            queues,
            Duration::from_secs(15),
            shutdown,
            no_end(),
        ));
        // The writer starts, then the ping falls due while thousands of
        // frames are still waiting.
        tokio::task::yield_now().await;
        tokio::time::advance(Duration::from_secs(15)).await;

        let mut texts_before_ping = None;
        let mut texts = 0u32;
        while texts < QUEUED {
            match written.next().await.expect("the writer is running") {
                Message::Ping(_) if texts_before_ping.is_none() => {
                    texts_before_ping = Some(texts);
                }
                Message::Text(_) => texts += 1,
                _ => {}
            }
        }
        let before = texts_before_ping.expect("no ping was sent");
        assert!(
            before < QUEUED - 1_000,
            "the ping waited behind {before} of {QUEUED} queued frames"
        );
        writer.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_stalled_write_still_sees_the_restart() {
        let (tx, queues) = outbox(1 << 20, 8);
        tx.try_send(data_event(1));
        let (stop, shutdown) = watch::channel(None);
        let writer = tokio::spawn(write_loop(
            StalledSink,
            queues,
            Duration::from_secs(15),
            shutdown,
            no_end(),
        ));
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert!(!writer.is_finished(), "the stalled write finished");
        let started = Instant::now();
        stop.send(Some(0)).unwrap();
        assert_eq!(writer.await.unwrap(), SocketEnd::Restarting);
        assert!(
            started.elapsed() <= CLOSE_TIMEOUT,
            "the restart waited {:?} on a stalled socket",
            started.elapsed()
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_write_that_never_finishes_breaks_the_socket() {
        let (tx, queues) = outbox(1 << 20, 8);
        tx.try_send(data_event(1));
        let (_stop, shutdown) = watch::channel(None);
        let started = Instant::now();
        let end = write_loop(
            StalledSink,
            queues,
            Duration::from_secs(15),
            shutdown,
            no_end(),
        )
        .await;
        assert_eq!(end, SocketEnd::Closed);
        assert_eq!(started.elapsed(), WRITE_TIMEOUT);
    }

    #[tokio::test(start_paused = true)]
    async fn the_idle_clock_starts_when_the_reader_does() {
        // serve_peer makes its reader after the start-up writes, so slow
        // start-up work never counts against the peer's 45 s.
        let (_inbound, stream) = futures::channel::mpsc::unbounded::<
            std::result::Result<Message, std::convert::Infallible>,
        >();
        let writer = tokio::spawn(std::future::pending::<SocketEnd>());
        tokio::time::sleep(Duration::from_secs(30)).await;
        let started = Instant::now();
        let mut reader = PeerReader::new(
            stream,
            writer,
            Arc::new(Notify::new()),
            no_end(),
            Liveness::RELAY,
            false,
        );
        loop {
            if let super::Inbound::End(end) = reader.next().await {
                assert_eq!(end, SocketEnd::Idle);
                break;
            }
        }
        assert_eq!(started.elapsed(), Liveness::RELAY.idle_timeout);
        reader.stop();
    }

    #[tokio::test(start_paused = true)]
    async fn a_connected_daemon_refreshes_last_seen_every_minute() {
        let state = inert_state();
        let daemon = authed("daemon");
        let device = daemon.device.id;
        let (socket, task) = spawn_peer(&state, daemon);
        connection_of(&state.relay, device).await;
        // Let start-up finish so the reader is running.
        tokio::time::sleep(Duration::from_secs(1)).await;
        assert_eq!(state.relay.heartbeats(), 0);
        // Keep the socket alive with a pong every 30 s for a little over two
        // minutes.
        for _ in 0..4 {
            tokio::time::sleep(Duration::from_secs(30)).await;
            socket
                .inbound
                .unbounded_send(Ok(Message::Pong(Default::default())))
                .unwrap();
        }
        tokio::time::sleep(Duration::from_secs(5)).await;
        assert_eq!(
            state.relay.heartbeats(),
            2,
            "expected heartbeats at 60 s and 120 s"
        );
        drop(socket);
        assert_eq!(task.await.unwrap(), SocketEnd::Closed);
    }

    #[tokio::test(start_paused = true)]
    async fn guest_chunks_count_against_a_stalled_daemons_budget() {
        let hub = RelayHub::new();
        let device = Uuid::now_v7();
        let (mut daemon_peer, _) = peer(device, Uuid::now_v7(), Some(Uuid::now_v7()), 1024);
        let (small, queues) = outbox(MIN_QUEUE_BYTES, 1024);
        daemon_peer.tx = small;
        let link = link_for(device, daemon_peer.connection_id);
        hub.register(daemon_peer).await;
        let chunk = |seq: u64| RelayServerEvent::Frame {
            frame: RelayFrame {
                conn_id: String::new(),
                kind: RelayFrameKind::GuestHttpChunk,
                payload: serde_json::to_vec(&rein_protocol::GuestHttpChunk {
                    request_id: "g1".into(),
                    seq,
                    last: false,
                    body: vec![0; rein_protocol::GUEST_CHUNK_BYTES],
                })
                .unwrap(),
            },
        };
        let one = match &chunk(0) {
            RelayServerEvent::Frame { frame } => frame_cost(frame),
            _ => unreachable!(),
        };
        // An empty queue takes one chunk, however large.
        hub.send_wait_to(link, chunk(0), Duration::from_secs(2))
            .await
            .unwrap();
        let started = Instant::now();
        let error = hub
            .send_wait_to(link, chunk(1), Duration::from_secs(2))
            .await
            .unwrap_err();
        assert_eq!(error.body().code, "relay_backpressure");
        assert_eq!(started.elapsed(), Duration::from_secs(2));
        assert_eq!(
            queues.budget().queued(),
            one,
            "the relay held more than one chunk"
        );
        drop(queues);
    }

    // ---- council round 2: lifecycle order, open allowance, closure ----

    fn kinds(rx: &mut Outbox) -> Vec<String> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .map(|event| match event {
                RelayServerEvent::Frame { frame } => format!("{:?}:{}", frame.kind, frame.conn_id),
                RelayServerEvent::Error { conn_id, error } => {
                    format!("error:{}:{}", conn_id.unwrap_or_default(), error.code)
                }
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[tokio::test]
    async fn a_reopened_conn_id_never_gets_the_previous_sessions_close_after_its_open() {
        let hub = RelayHub::new();
        let user = Uuid::now_v7();
        let (daemon_peer, mut daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 64);
        let (client_peer, _client_rx) = peer(Uuid::now_v7(), user, None, 8);
        let (c, d) = (client_peer.connection_id, daemon_peer.connection_id);
        hub.register(daemon_peer.clone()).await;
        hub.register(client_peer.clone()).await;
        let machine = daemon_peer.machine_id.unwrap().to_string();
        let first = session("c1", &client_peer, &daemon_peer, c, d);
        hub.open(first.clone(), RelayFrame::open("c1", machine.clone()))
            .await
            .unwrap();
        hub.route(c, RelayFrame::data("c1", b"x".to_vec()))
            .await
            .unwrap();
        // The peer's close carries a payload the relay must not forward.
        hub.route(
            c,
            RelayFrame {
                conn_id: "c1".into(),
                kind: RelayFrameKind::Close,
                payload: vec![1; 64],
            },
        )
        .await
        .unwrap();
        hub.open(first, RelayFrame::open("c1", machine))
            .await
            .unwrap();
        assert_eq!(
            kinds(&mut daemon_rx),
            ["Open:c1", "Data:c1", "Close:c1", "Open:c1"]
        );
    }

    #[tokio::test]
    async fn an_open_past_the_daemons_allowance_is_refused_and_its_sessions_live_on() {
        let state = inert_state();
        let user = Uuid::now_v7();
        let (daemon_peer, _daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 64);
        let overloaded = daemon_peer.tx.overloaded();
        let (client_peer, _client_rx) = peer(Uuid::now_v7(), user, None, 8);
        let (c, d) = (client_peer.connection_id, daemon_peer.connection_id);
        state.relay.register(daemon_peer.clone()).await;
        state.relay.register(client_peer.clone()).await;
        let machine = daemon_peer.machine_id.unwrap().to_string();
        for n in 0..outbox::OPEN_ALLOWANCE {
            let conn_id = format!("c{n}");
            state
                .relay
                .open(
                    session(&conn_id, &client_peer, &daemon_peer, c, d),
                    RelayFrame::open(conn_id.clone(), machine.clone()),
                )
                .await
                .unwrap();
        }
        let error = state
            .relay
            .open(
                session("late", &client_peer, &daemon_peer, c, d),
                RelayFrame::open("late", machine),
            )
            .await
            .unwrap_err();
        assert_eq!(error.body().code, "relay_backpressure");
        assert!(
            futures::FutureExt::now_or_never(overloaded.notified()).is_none(),
            "one refused open flagged the daemon socket"
        );
        let sessions = read_lock(&state.relay.sessions);
        assert!(!sessions.contains_key("late"), "a refused open was kept");
        assert_eq!(sessions.len(), outbox::OPEN_ALLOWANCE);
    }

    #[tokio::test(start_paused = true)]
    async fn a_guest_frame_waiting_for_room_fails_as_soon_as_the_daemon_goes() {
        let hub = Arc::new(RelayHub::new());
        let device = Uuid::now_v7();
        let (daemon_peer, daemon_rx) = peer(device, Uuid::now_v7(), Some(Uuid::now_v7()), 1);
        let budget = Arc::clone(daemon_peer.tx.budget());
        let link = link_for(device, daemon_peer.connection_id);
        hub.register(daemon_peer).await;
        hub.send_wait_to(link, data_event(0), Duration::from_secs(30))
            .await
            .unwrap();
        let waiting = {
            let hub = Arc::clone(&hub);
            tokio::spawn(async move {
                let started = Instant::now();
                let outcome = hub
                    .send_wait_to(link, data_event(1), Duration::from_secs(30))
                    .await;
                (outcome, started.elapsed())
            })
        };
        while budget.waiting() == 0 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(Duration::from_secs(2)).await;
        // The daemon's socket task ends and its writer drops the outbox.
        drop(daemon_rx);
        let (outcome, waited) = waiting.await.unwrap();
        assert_eq!(outcome.unwrap_err().body().code, "peer_offline");
        assert_eq!(waited, Duration::from_secs(2));
    }

    #[tokio::test(start_paused = true)]
    async fn a_replaced_socket_closes_without_writing_its_backlog() {
        let (tx, queues) = outbox(1 << 20, 1024);
        for n in 0..100 {
            tx.try_send(data_event(n));
        }
        drop(tx);
        let (sink, mut written) = futures::channel::mpsc::unbounded();
        let (_stop, shutdown) = watch::channel(None);
        let end = write_loop(sink, queues, Duration::from_secs(15), shutdown, no_end()).await;
        assert_eq!(end, SocketEnd::Released);
        let messages: Vec<Message> = std::iter::from_fn(|| written.try_recv().ok()).collect();
        assert_eq!(messages, [Message::Close(None)]);
    }

    /// Sends a relay ping frame on a fake socket and waits for its echo.
    async fn echo(socket: &mut FakeSocket, tag: &str) {
        let frame = RelayFrame {
            conn_id: tag.to_owned(),
            kind: RelayFrameKind::Ping,
            payload: tag.as_bytes().to_vec(),
        };
        socket
            .inbound
            .unbounded_send(Ok(Message::Text(
                serde_json::to_string(&frame).unwrap().into(),
            )))
            .unwrap();
        loop {
            let Message::Text(text) = socket.outbound.next().await.expect("socket open") else {
                continue;
            };
            if let Ok(RelayServerEvent::Frame { frame }) =
                serde_json::from_str::<RelayServerEvent>(text.as_str())
                && frame.kind == RelayFrameKind::Ping
                && frame.conn_id == tag
            {
                return;
            }
        }
    }

    #[tokio::test]
    async fn a_socket_whose_credential_cannot_be_rechecked_is_dropped() {
        // No database answers, so the re-check after registering fails
        // twice: the socket closes rather than staying up unchecked.
        let state = inert_state();
        state
            .relay
            .assume_credentials_live
            .store(false, std::sync::atomic::Ordering::Relaxed);
        let phone = authed("mobile");
        let device = phone.device.id;
        let (mut socket, task) = spawn_peer(&state, phone);
        let end = tokio::time::timeout(Duration::from_secs(10), task)
            .await
            .expect("the socket ends")
            .unwrap();
        assert_eq!(end, SocketEnd::Released);
        assert!(!state.relay.online(device).await);
        assert!(
            socket
                .written()
                .iter()
                .any(|message| matches!(message, Message::Close(_))),
            "the client is told to go"
        );
    }

    #[tokio::test]
    async fn a_socket_whose_session_family_is_revoked_closes_with_4001_and_ends_its_sessions() {
        // A copied refresh token's reuse revokes the family (ADR-011); the
        // socket opened under it must not keep relaying (ADR-218).
        let state = inert_state();
        let phone = authed("mobile");
        let (device, family, user) = (phone.device.id, phone.session.family_id, phone.user.id);
        let (daemon_peer, mut daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 8);
        let daemon_connection = daemon_peer.connection_id;
        state.relay.register(daemon_peer.clone()).await;
        let (mut socket, task) = spawn_peer(&state, phone);
        let phone_connection = connection_of(&state.relay, device).await;
        echo(&mut socket, "ready").await;
        let phone_peer = read_lock(&state.relay.peers)
            .get(phone_connection)
            .cloned()
            .unwrap();
        write_lock(&state.relay.sessions).insert(
            "c1".into(),
            session(
                "c1",
                &phone_peer,
                &daemon_peer,
                phone_connection,
                daemon_connection,
            ),
        );
        drop(phone_peer);
        // Another family's socket is untouched.
        let other = authed("desktop");
        let other_device = other.device.id;
        let (mut other_socket, other_task) = spawn_peer(&state, other);
        echo(&mut other_socket, "other").await;

        assert_eq!(
            state.relay.end_families(&[family], CredentialEnd::Revoked),
            1
        );
        let end = tokio::time::timeout(Duration::from_secs(5), task)
            .await
            .expect("the socket ends")
            .unwrap();
        assert_eq!(end, SocketEnd::CredentialEnded);
        let close = socket
            .written()
            .into_iter()
            .find_map(|message| match message {
                Message::Close(Some(frame)) => Some(frame),
                _ => None,
            })
            .expect("the peer is told why");
        assert_eq!(close.code, CREDENTIAL_CLOSE_CODE);
        assert_eq!(close.reason.as_str(), "credential_revoked");
        assert!(!state.relay.online(device).await);
        assert!(
            is_close(&daemon_rx.recv().await.expect("daemon queue"), "c1"),
            "the session's other end was not told"
        );
        assert_eq!(
            state.relay.watched_sockets(),
            1,
            "the closed socket is still watched"
        );
        assert!(state.relay.online(other_device).await);
        echo(&mut other_socket, "still-there").await;
        drop(other_socket);
        other_task.await.unwrap();
    }

    #[tokio::test]
    async fn an_aborted_socket_task_stops_watching_its_sign_in() {
        // Its family must not be re-checked for good after the task is gone,
        // whichever way it ended.
        let state = inert_state();
        let phone = authed("mobile");
        let device = phone.device.id;
        let (mut socket, task) = spawn_peer(&state, phone);
        connection_of(&state.relay, device).await;
        echo(&mut socket, "ready").await;
        assert_eq!(state.relay.watched_sockets(), 1);
        task.abort();
        assert!(task.await.unwrap_err().is_cancelled());
        assert_eq!(
            state.relay.watched_sockets(),
            0,
            "the aborted socket is still watched"
        );
        assert!(state.relay.watched_families().is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_blocked_database_never_holds_up_a_daemons_sessions() {
        // A database that accepts connections and never answers: every query
        // waits out the pool's 10 s acquire timeout.
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "postgres://inert:inert@{}/rein",
            silent.local_addr().unwrap()
        );
        let state = inert_state_on(&url, Duration::from_secs(10), |_| {});
        let daemon = authed("daemon");
        let device = daemon.device.id;
        let (mut socket, task) = spawn_peer(&state, daemon);
        connection_of(&state.relay, device).await;
        // The first echo comes once start-up is done and the reader runs.
        echo(&mut socket, "ready").await;

        // Keep the socket alive until its first heartbeat is queued.
        while state.relay.heartbeats() == 0 {
            tokio::time::sleep(Duration::from_secs(1)).await;
            socket
                .inbound
                .unbounded_send(Ok(Message::Pong(Default::default())))
                .unwrap();
        }
        // The writer is now stuck on the silent database, and the socket
        // still answers at once.
        let started = Instant::now();
        echo(&mut socket, "after-heartbeat").await;
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "the read loop waited on the database"
        );
        assert_eq!(
            state.relay.heartbeats_written(),
            0,
            "the heartbeat was written already, so nothing was blocked"
        );
        // The writer gives the stuck write up after its own timeout, not the
        // pool's 10 s, so nothing queued behind it waits that long.
        tokio::time::timeout(HEARTBEAT_WRITE_TIMEOUT + Duration::from_secs(1), async {
            while state.relay.heartbeats_timed_out() == 0 {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
        })
        .await
        .expect("the batch exceeded its deadline");
        assert_eq!(state.relay.heartbeats_timed_out(), 1);
        assert_eq!(state.relay.heartbeats_failed(), 0);
        assert_eq!(state.relay.heartbeats_written(), 0);
        drop(socket);
        task.await.unwrap();
        drop(silent);
    }

    /// A state whose database accepts connections and never answers, so
    /// every query waits out the pool's 10 s acquire timeout.
    fn silent_database_state() -> (AppState, std::net::TcpListener) {
        let silent = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let url = format!(
            "postgres://inert:inert@{}/rein",
            silent.local_addr().unwrap()
        );
        (
            inert_state_on(&url, Duration::from_secs(10), |_| {}),
            silent,
        )
    }

    fn text(frame: &RelayFrame) -> Message {
        Message::Text(serde_json::to_string(frame).unwrap().into())
    }

    #[tokio::test(start_paused = true)]
    async fn an_activity_frame_never_holds_up_the_daemons_other_frames_on_a_slow_database() {
        // Each activity frame reads the machine's switch and claims the push
        // transition. On a database that is not answering, the daemon's
        // thread streams behind it must keep flowing (ADR-218).
        let (state, silent) = silent_database_state();
        let daemon = authed("daemon");
        let device = daemon.device.id;
        let (mut socket, task) = spawn_peer(&state, daemon);
        connection_of(&state.relay, device).await;
        echo(&mut socket, "ready").await;

        let activity = rein_protocol::AgentActivity {
            thread_id: rein_protocol::ThreadId::new("th_slow"),
            thread_title: "Fix the thing".into(),
            project_name: "rein".into(),
            state: rein_protocol::AgentAlertState::Approval,
            at: Utc::now(),
            transition: "t1".into(),
        };
        let started = Instant::now();
        socket
            .inbound
            .unbounded_send(Ok(text(&frame(serde_json::to_vec(&activity).unwrap()))))
            .unwrap();
        echo(&mut socket, "after-activity").await;
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "the read loop waited on the database"
        );
        drop(socket);
        task.await.unwrap();
        drop(silent);
    }

    /// The next error the relay wrote to `socket`, as `(conn_id, code)`.
    async fn next_error(socket: &mut FakeSocket) -> (Option<String>, String) {
        loop {
            let Message::Text(text) = socket.outbound.next().await.expect("socket open") else {
                continue;
            };
            if let Ok(RelayServerEvent::Error { conn_id, error }) =
                serde_json::from_str::<RelayServerEvent>(text.as_str())
            {
                return (conn_id, error.code);
            }
        }
    }

    fn activity_frame(thread: &str, title: String) -> Message {
        let activity = rein_protocol::AgentActivity {
            thread_id: rein_protocol::ThreadId::new(thread),
            thread_title: title,
            project_name: "rein".into(),
            state: rein_protocol::AgentAlertState::Approval,
            at: Utc::now(),
            transition: format!("{thread}-1"),
        };
        text(&frame(serde_json::to_vec(&activity).unwrap()))
    }

    #[tokio::test(start_paused = true)]
    async fn a_daemons_activity_is_capped_at_the_configured_rate_and_oversized_frames_are_refused()
    {
        // `REIN_CONNECT_RATE_ACTIVITY_PER_MINUTE` reaches the socket's
        // activity task, and a frame too large to keep is never queued.
        let state = inert_state_with(|config| config.rate_limits.activity_per_minute = 1);
        let daemon = authed("daemon");
        let device = daemon.device.id;
        let key = daemon.device.machine_id.unwrap().to_string();
        let (mut socket, task) = spawn_peer(&state, daemon);
        connection_of(&state.relay, device).await;
        echo(&mut socket, "ready").await;

        socket
            .inbound
            .unbounded_send(Ok(activity_frame(
                "big",
                "x".repeat(activity::ACTIVITY_PAYLOAD_BYTES),
            )))
            .unwrap();
        assert_eq!(
            next_error(&mut socket).await,
            (None, "activity_too_large".to_owned())
        );
        assert!(state.relay.activity.queue(&key).is_none());

        for thread in ["a", "b"] {
            socket
                .inbound
                .unbounded_send(Ok(activity_frame(thread, "A thread".into())))
                .unwrap();
        }
        // One frame a minute: the second waits for the window, and the
        // daemon is told.
        tokio::time::timeout(Duration::from_secs(30), async {
            while next_error(&mut socket).await.1 != "activity_rate_limited" {}
        })
        .await
        .expect("the configured cap never held a frame back");
        let queue = state
            .relay
            .activity
            .queue(&key)
            .expect("the computer's queue");
        assert_eq!(queue.len(), 1, "the capped frame is not waiting");
        drop(socket);
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn first_frame_does_not_wait_for_the_connected_audit() {
        let (state, _silent) = silent_database_state();
        let daemon = authed("daemon");
        let device = daemon.device.id;
        let (mut socket, task) = spawn_peer(&state, daemon);
        connection_of(&state.relay, device).await;
        // Presence, a pre-hello downgrade and the snapshot each spend
        // the 10 s database timeout. A fourth wait would be the audit.
        tokio::time::timeout(Duration::from_secs(35), echo(&mut socket, "first"))
            .await
            .expect("first frame waited for audit");
        drop(socket);
        task.await.unwrap();
    }

    #[tokio::test(start_paused = true)]
    async fn a_hello_never_holds_up_the_daemons_other_frames_on_a_slow_database() {
        // The hello records the daemon's account-link support in the
        // database; that write must not stall the socket (ADR-218).
        let (state, silent) = silent_database_state();
        let daemon = authed("daemon");
        let device = daemon.device.id;
        let (mut socket, task) = spawn_peer(&state, daemon);
        connection_of(&state.relay, device).await;
        echo(&mut socket, "ready").await;
        let hello = RelayFrame {
            conn_id: String::new(),
            kind: RelayFrameKind::Hello,
            payload: serde_json::to_vec(&rein_protocol::RelayHello {
                features: vec![rein_protocol::RELAY_FEATURE_ACCOUNT_LINKS.to_owned()],
            })
            .unwrap(),
        };
        let started = Instant::now();
        socket.inbound.unbounded_send(Ok(text(&hello))).unwrap();
        echo(&mut socket, "after-hello").await;
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "the read loop waited on the database"
        );
        drop(socket);
        task.await.unwrap();
        drop(silent);
    }

    #[tokio::test(start_paused = true)]
    async fn an_open_waiting_on_a_slow_database_never_holds_up_the_sockets_other_sessions() {
        // A phone holds one socket for all its computers. Its open to one of
        // them waits on the database; its live session to another must not.
        let (state, silent) = silent_database_state();
        let phone = authed("mobile");
        let (device, user) = (phone.device.id, phone.user.id);
        let (daemon_peer, mut daemon_rx) = peer(Uuid::now_v7(), user, Some(Uuid::now_v7()), 64);
        let daemon_connection = daemon_peer.connection_id;
        state.relay.register(daemon_peer.clone()).await;
        let (mut socket, task) = spawn_peer(&state, phone);
        let phone_connection = connection_of(&state.relay, device).await;
        echo(&mut socket, "ready").await;
        let phone_peer = read_lock(&state.relay.peers)
            .get(phone_connection)
            .cloned()
            .unwrap();
        write_lock(&state.relay.sessions).insert(
            "live".into(),
            session(
                "live",
                &phone_peer,
                &daemon_peer,
                phone_connection,
                daemon_connection,
            ),
        );
        drop(phone_peer);

        let started = Instant::now();
        for frame in [
            RelayFrame::open("slow", Uuid::now_v7().to_string()),
            RelayFrame::data("slow", b"msg1".to_vec()),
            RelayFrame::data("live", b"stream".to_vec()),
        ] {
            socket.inbound.unbounded_send(Ok(text(&frame))).unwrap();
        }
        let event = daemon_rx.recv().await.expect("daemon queue");
        assert_eq!(
            started.elapsed(),
            Duration::ZERO,
            "the live session waited for another session's open"
        );
        assert!(matches!(&event, RelayServerEvent::Frame { frame }
            if frame.kind == RelayFrameKind::Data && frame.conn_id == "live"));

        // The open fails once the pool gives up, under its own conn_id; the
        // data held behind it is dropped with it, not answered.
        let mut errors = Vec::new();
        while errors.is_empty() {
            let Message::Text(text) = socket.outbound.next().await.expect("socket open") else {
                continue;
            };
            if let Ok(RelayServerEvent::Error { conn_id, error }) =
                serde_json::from_str::<RelayServerEvent>(text.as_str())
            {
                errors.push((conn_id, error.code));
            }
        }
        assert_eq!(errors[0].0.as_deref(), Some("slow"));
        assert_ne!(errors[0].1, "session_not_found");
        assert!(
            daemon_rx.try_recv().is_err(),
            "a frame of the refused open reached the daemon"
        );
        assert!(socket.written().iter().all(|message| match message {
            Message::Text(text) => !text.as_str().contains("session_not_found"),
            _ => true,
        }));
        drop(socket);
        task.await.unwrap();
        drop(silent);
    }

    #[tokio::test]
    async fn the_heartbeat_queue_is_capped_and_forgets_retired_sockets() {
        let state = inert_state();
        // No writer: entries stay put so the test can count them.
        state
            .relay
            .heartbeat_queue
            .started
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let now = Utc::now();
        for _ in 0..HEARTBEAT_QUEUE_CAP {
            state
                .relay
                .queue_heartbeat(&state.store, Uuid::now_v7(), Uuid::now_v7(), now);
        }
        assert_eq!(state.relay.heartbeats_pending(), HEARTBEAT_QUEUE_CAP);
        state
            .relay
            .queue_heartbeat(&state.store, Uuid::now_v7(), Uuid::now_v7(), now);
        assert_eq!(
            state.relay.heartbeats_pending(),
            HEARTBEAT_QUEUE_CAP,
            "the queue grew past its cap"
        );
        assert_eq!(state.relay.heartbeats_dropped(), 1);
        let _ = state.relay.heartbeat_queue.take();

        // A socket that ends takes its waiting heartbeat with it, but not one
        // a newer socket of the same daemon queued.
        let (device, old, new) = (Uuid::now_v7(), Uuid::now_v7(), Uuid::now_v7());
        state.relay.queue_heartbeat(&state.store, device, old, now);
        state.relay.forget_heartbeat(device, old);
        assert_eq!(state.relay.heartbeats_pending(), 0);
        state.relay.queue_heartbeat(&state.store, device, new, now);
        state.relay.forget_heartbeat(device, old);
        assert_eq!(state.relay.heartbeats_pending(), 1);
    }

    #[tokio::test(start_paused = true)]
    async fn failed_heartbeat_batches_count_devices_and_never_count_as_writes() {
        let state = inert_state();
        // A closed pool fails immediately, distinct from a timed-out write.
        state.store.pool().close().await;
        for _ in 0..=HEARTBEAT_BATCH {
            state
                .relay
                .queue_heartbeat(&state.store, Uuid::now_v7(), Uuid::now_v7(), Utc::now());
        }
        tokio::time::timeout(Duration::from_secs(1), async {
            while state.relay.heartbeats_failed() <= HEARTBEAT_BATCH as u64 {
                tokio::time::sleep(HEARTBEAT_GATHER).await;
            }
        })
        .await
        .expect("both batches finished");
        assert_eq!(
            state.relay.heartbeat_queue.batches.load(Ordering::Relaxed),
            2
        );
        assert_eq!(state.relay.heartbeats_failed(), HEARTBEAT_BATCH as u64 + 1);
        assert_eq!(state.relay.heartbeats_written(), 0);
        assert_eq!(state.relay.heartbeats_timed_out(), 0);
        assert_eq!(state.relay.heartbeats_dropped(), 0);
    }

    #[tokio::test]
    async fn heartbeats_for_one_daemon_coalesce_to_the_latest() {
        let state = inert_state();
        let device = Uuid::now_v7();
        let at = |secs: i64| DateTime::<Utc>::from_timestamp(1_800_000_000 + secs, 0).unwrap();
        // Queued without a writer having run yet: only the latest survives.
        {
            let queue = &state.relay.heartbeat_queue;
            queue
                .started
                .store(true, std::sync::atomic::Ordering::SeqCst);
        }
        let socket = Uuid::now_v7();
        state
            .relay
            .queue_heartbeat(&state.store, device, socket, at(60));
        state
            .relay
            .queue_heartbeat(&state.store, device, socket, at(30));
        state
            .relay
            .queue_heartbeat(&state.store, device, socket, at(120));
        assert_eq!(state.relay.heartbeats(), 3);
        assert_eq!(state.relay.heartbeat_queue.take(), [(device, at(120))]);
    }

    #[tokio::test(start_paused = true)]
    async fn an_upgrade_still_authenticating_holds_the_drain() {
        // An upgrade parked in authentication must already count as a socket,
        // or a shutdown that starts now could exit before it upgrades and its
        // socket would never get 1012.
        let state = inert_state();
        let gate = state.relay.gate_authentication();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let address = listener.local_addr().unwrap();
        let (stop, stopped) = oneshot::channel::<()>();
        let server = tokio::spawn(crate::serve_until(listener, state.clone(), async {
            let _ = stopped.await;
        }));
        let client = tokio::spawn(tokio_tungstenite::connect_async(format!(
            "ws://{address}/relay"
        )));
        gate.reached.notified().await;
        assert_eq!(
            state.relay.open_sockets(),
            1,
            "the parked upgrade was not counted"
        );

        stop.send(()).unwrap();
        while !state.relay.shutting_down() {
            tokio::task::yield_now().await;
        }
        let stopping = Instant::now();
        for _ in 0..20 {
            tokio::task::yield_now().await;
            assert!(
                !server.is_finished(),
                "the relay exited with an upgrade still in flight"
            );
        }

        gate.release.notify_one();
        match client.await.unwrap() {
            Err(tokio_tungstenite::tungstenite::Error::Http(response)) => {
                // This request carried no token; what matters is that it was
                // answered before the relay exited.
                assert_eq!(response.status(), 401);
            }
            other => panic!("unexpected upgrade result: {other:?}"),
        }
        server.await.unwrap().unwrap();
        assert!(
            stopping.elapsed() < DRAIN_TIMEOUT,
            "the relay only exited when its drain gave up"
        );
        assert_eq!(state.relay.open_sockets(), 0);
    }

    #[tokio::test(start_paused = true)]
    async fn a_socket_that_upgrades_after_the_shutdown_began_still_gets_1012() {
        let state = inert_state();
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        // Counted while it authenticated, before the shutdown.
        let counted = state.relay.track_socket();
        let (stop, stopped) = oneshot::channel::<()>();
        let server = tokio::spawn(crate::serve_until(listener, state.clone(), async {
            let _ = stopped.await;
        }));
        stop.send(()).unwrap();
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert!(
            !server.is_finished(),
            "the drain did not wait for the upgrade"
        );

        // The upgrade completes now; its socket closes for the restart.
        let (mut socket, task) = {
            let (inbound, stream) = futures::channel::mpsc::unbounded();
            let (sink, outbound) = futures::channel::mpsc::unbounded();
            let state = state.clone();
            let task = tokio::spawn(async move {
                let _counted = counted;
                serve_peer(
                    state,
                    sink,
                    stream,
                    authed("desktop"),
                    false,
                    false,
                    Liveness::RELAY,
                )
                .await
            });
            (FakeSocket { inbound, outbound }, task)
        };
        assert_eq!(task.await.unwrap(), SocketEnd::Restarting);
        assert!(socket.written().iter().any(|message| matches!(message,
            Message::Close(Some(frame)) if frame.code == rein_protocol::RELAY_RESTART_CLOSE_CODE)));
        tokio::time::timeout(Duration::from_secs(1), server)
            .await
            .expect("the relay exited once the late socket closed")
            .unwrap()
            .unwrap();
    }

    /// A sink that takes `delay` to accept each message.
    struct SlowSink {
        inner: futures::channel::mpsc::UnboundedSender<Message>,
        delay: Duration,
        ready: Option<std::pin::Pin<Box<tokio::time::Sleep>>>,
    }

    impl Sink<Message> for SlowSink {
        type Error = futures::channel::mpsc::SendError;

        fn poll_ready(
            mut self: std::pin::Pin<&mut Self>,
            cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::result::Result<(), Self::Error>> {
            let delay = self.delay;
            let ready = self
                .ready
                .get_or_insert_with(|| Box::pin(tokio::time::sleep(delay)));
            ready.as_mut().poll(cx).map(Ok)
        }

        fn start_send(
            mut self: std::pin::Pin<&mut Self>,
            message: Message,
        ) -> std::result::Result<(), Self::Error> {
            self.ready = None;
            self.inner
                .unbounded_send(message)
                .map_err(|error| error.into_send_error())
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::result::Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_close(
            self: std::pin::Pin<&mut Self>,
            _: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::result::Result<(), Self::Error>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_overload_during_a_restart_still_lets_the_1012_go_out() {
        let state = inert_state();
        let client = authed("desktop");
        let device = client.device.id;
        let (inbound, stream) = futures::channel::mpsc::unbounded::<
            std::result::Result<Message, std::convert::Infallible>,
        >();
        let (inner, mut outbound) = futures::channel::mpsc::unbounded();
        let sink = SlowSink {
            inner,
            delay: Duration::from_millis(500),
            ready: None,
        };
        let task = tokio::spawn(serve_peer(
            state.clone(),
            sink,
            stream,
            client,
            false,
            false,
            Liveness::RELAY,
        ));
        let connection = connection_of(&state.relay, device).await;
        tokio::time::sleep(Duration::from_secs(1)).await;

        // The restart and an overflowing control lane land together: the
        // reader sees the overload at once, while the writer's close takes
        // 500 ms to go out.
        state.relay.begin_shutdown();
        for _ in 0..=CONTROL_QUEUE_DEPTH {
            let _ = state
                .relay
                .send_to(
                    connection,
                    RelayServerEvent::Presence {
                        presence: PresenceUpdate {
                            machine_id: "m".into(),
                            online: true,
                            last_seen: None,
                            last_seen_at: None,
                            online_since: None,
                        },
                    },
                )
                .await;
        }
        let end = task.await.unwrap();
        assert!(matches!(end, SocketEnd::Overloaded | SocketEnd::Restarting));
        let written: Vec<Message> = std::iter::from_fn(|| outbound.try_recv().ok()).collect();
        assert!(
            written.iter().any(|message| matches!(message,
                Message::Close(Some(frame)) if frame.code == rein_protocol::RELAY_RESTART_CLOSE_CODE)),
            "the restart close was aborted: {written:?}"
        );
        drop(inbound);
    }

    #[tokio::test]
    async fn a_conn_id_past_its_limit_is_refused_for_every_frame_kind() {
        let state = inert_state();
        let client = authed("desktop");
        let (client_peer, mut rx) = peer(client.device.id, client.user.id, None, 8);
        let connection = client_peer.connection_id;
        state.relay.register(client_peer).await;
        let long = "c".repeat(outbox::MAX_CONN_ID_BYTES + 1);
        let (log_tx, _log_rx) = mpsc::channel(RELAY_LOG_QUEUE_CAPACITY);
        let mut work = SocketWork::new(&client, log_tx);
        for kind in [
            RelayFrameKind::Open,
            RelayFrameKind::Data,
            RelayFrameKind::Close,
            RelayFrameKind::Ping,
        ] {
            let frame = RelayFrame {
                conn_id: long.clone(),
                kind,
                payload: Vec::new(),
            };
            handle_text(
                &state,
                &client,
                connection,
                &mut work,
                &serde_json::to_string(&frame).unwrap(),
            )
            .await;
            match rx.try_recv().expect("an answer") {
                RelayServerEvent::Error { conn_id, error } => {
                    assert_eq!(conn_id, None, "the long conn_id was echoed back");
                    assert_eq!(error.code, "conn_id_too_long");
                }
                other => panic!("unexpected event for {kind:?}: {other:?}"),
            }
        }
        assert!(rx.try_recv().is_err());
        assert!(read_lock(&state.relay.sessions).is_empty());
    }

    #[tokio::test]
    async fn session_table_indexes_empty_when_sessions_close_or_sockets_unregister() {
        let hub = RelayHub::new();
        let user = Uuid::now_v7();
        let machine = Uuid::now_v7();
        let (daemon_peer, _drx) = peer(Uuid::now_v7(), user, Some(machine), 8);
        let (client_peer, _crx) = peer(Uuid::now_v7(), user, None, 8);
        let daemon_conn = daemon_peer.connection_id;
        let client_dev = client_peer.device_id;
        let client_conn = client_peer.connection_id;
        hub.register(daemon_peer.clone()).await;
        hub.register(client_peer.clone()).await;

        {
            let mut sessions = write_lock(&hub.sessions);
            sessions.insert(
                "c1".into(),
                session("c1", &client_peer, &daemon_peer, client_conn, daemon_conn),
            );
            sessions.insert(
                "c2".into(),
                session("c2", &client_peer, &daemon_peer, client_conn, daemon_conn),
            );
            assert_eq!(sessions.by_connection.len(), 2);
            assert!(sessions.remove("c1").is_some());
            assert_eq!(sessions.len(), 1);
        }

        hub.unregister(client_dev, client_conn).await;

        let sessions = read_lock(&hub.sessions);
        assert!(sessions.is_empty());
        assert!(
            sessions.by_connection.is_empty(),
            "secondary connection index leaked entries: {:?}",
            sessions.by_connection
        );
    }

    #[tokio::test(start_paused = true)]
    async fn non_daemon_reader_emits_no_heartbeats_and_lazy_idle_tracks_last_frame() {
        let (inbound, stream) = futures::channel::mpsc::unbounded::<
            std::result::Result<Message, std::convert::Infallible>,
        >();
        let writer = tokio::spawn(std::future::pending::<SocketEnd>());
        let started = Instant::now();
        let mut reader = PeerReader::new(
            stream,
            writer,
            Arc::new(Notify::new()),
            no_end(),
            Liveness::RELAY,
            false,
        );

        // Send frames at t=30s and t=70s (crossing the 60s daemon heartbeat
        // interval without ever seeing Inbound::Heartbeat).
        tokio::time::sleep(Duration::from_secs(30)).await;
        inbound
            .unbounded_send(Ok(Message::Text("one".into())))
            .unwrap();
        match reader.next().await {
            super::Inbound::Text(text) => assert_eq!(text.as_str(), "one"),
            _ => panic!("expected first text frame"),
        }

        tokio::time::sleep(Duration::from_secs(40)).await;
        inbound
            .unbounded_send(Ok(Message::Text("two".into())))
            .unwrap();
        match reader.next().await {
            super::Inbound::Text(text) => assert_eq!(text.as_str(), "two"),
            _ => panic!("expected second text frame without heartbeat"),
        }

        // Now stay silent; lazy idle timer must fire at 70s + 45s = 115s.
        match reader.next().await {
            super::Inbound::End(SocketEnd::Idle) => {}
            _ => panic!("expected idle timeout"),
        }
        assert_eq!(
            started.elapsed(),
            Duration::from_secs(70) + Liveness::RELAY.idle_timeout
        );
        reader.stop();
    }
}
