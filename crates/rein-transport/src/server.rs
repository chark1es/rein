//! The daemon-side secure session service.
//!
//! A client dials `/secure` on whichever path it likes. This service runs the
//! Noise handshake on that socket, binds the path to the logical session named
//! in the packet header, and then exposes the decrypted application frames as a
//! pair of channels. The daemon's protocol loop is unchanged: it sees the same
//! JSON and binary frames it sees over `/ws`.
//!
//! The service is transport-agnostic. [`Link`] is the only socket-shaped type,
//! so the same code runs over axum WebSockets, the mock relay in tests, or a
//! future QUIC adapter.
//!
//! Path policy on the daemon is deliberately simple (ADR-009): it does not
//! choose a path. It tracks every attached path and uses the most recently
//! attached one for outbound frames, which is the path the client just proved
//! alive. Losing that path leaves the session resumable, not dead.

use std::collections::{HashMap, VecDeque};
use std::sync::atomic::{AtomicBool, AtomicU32, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, RwLock};
use std::time::Duration;

// Tokio's clock is the real monotonic clock outside a paused test runtime, and
// lets tests advance the resume grace deterministically.
use tokio::time::Instant;

use async_trait::async_trait;
use tokio::sync::{mpsc, oneshot, watch};

use crate::DEFAULT_MAX_FRAME_BYTES;
use crate::engine::PathId;
use crate::keys::{DeviceIdentity, KEY_LEN};
use crate::noise::{NoiseError, RekeyLimits};
use crate::server_session::{
    LegacyMark, LegacyOpen, PairingPolicy, ServerHandshakeRead, ServerPath, ServerSession,
};
use crate::session::{AppFrame, Incoming, IncomingKind, Outgoing, ResumeTicket, SessionError};
use crate::wire::{
    Control, OpenMode, Packet, PacketKind, Record, RecordKind, RejectReason, SessionId, TOKEN_LEN,
    WireError, decode_handshake_open, encode_handshake_welcome,
};

/// One packet-oriented connection to a peer.
#[async_trait]
pub trait Link: Send {
    /// Relay paths share a bounded downstream queue with other sessions.
    fn is_relay(&self) -> bool {
        false
    }

    /// Sends one complete binary transport packet.
    async fn send_packet(&mut self, packet: Vec<u8>) -> Result<(), LinkError>;
    /// Receives the next packet, or `None` when the peer closed the socket.
    async fn recv_packet(&mut self) -> Result<Option<Vec<u8>>, LinkError>;
}

/// A link failure.
#[derive(Debug, thiserror::Error)]
pub enum LinkError {
    /// The socket failed.
    #[error("transport link failed: {0}")]
    Transport(String),
    /// The peer closed the connection.
    #[error("the transport link closed")]
    Closed,
}

/// Daemon policy and tuning for the secure transport.
#[derive(Clone, Debug)]
pub struct SecureOptions {
    /// The daemon's long-lived identity.
    pub identity: DeviceIdentity,
    /// Which device keys may attach.
    pub policy: PairingPolicy,
    /// One-time PSK for pairing a device that is not on the allowlist yet.
    pub psk: Option<[u8; TOKEN_LEN]>,
    /// Rekey policy for each path.
    pub rekey: RekeyLimits,
    /// How long a silent path is kept before it is closed.
    pub path_timeout: Duration,
    /// How long acknowledgements are coalesced.
    pub ack_delay_ms: u64,
    /// The shortest gap between two timer wake-ups of a path. A path sleeps
    /// until its next retransmit, coalesced ack or idle cut (ADR-127), so an
    /// idle path does not wake on a timer.
    pub tick: Duration,
    /// Largest application frame accepted from a client.
    pub max_frame_bytes: usize,
    /// Deadline for the handshake, Open and Welcome. Relay paths allow at
    /// least 20 s, with a separate proof deadline for allowed devices.
    pub handshake_timeout: Duration,
    /// How long the socket may stay silent after a `NotPaired` reject before
    /// the server gives up waiting for the client's `IKpsk2` restart.
    pub restart_timeout: Duration,
    /// How long a session with no attached path stays resumable, counted from
    /// its last authenticated record. Long enough to outlast a phone in the
    /// background or a tunnel blip; the retransmit buffer (1024 records /
    /// 16 MiB) still bounds what one detached session can hold, and a session
    /// whose buffer fills is closed early.
    pub resume_grace: Duration,
    /// How many detached sessions one device may hold at once. Older ones are
    /// reclaimed first, so a device that keeps starting fresh sessions cannot
    /// pin `resume_grace` worth of buffers per attempt.
    pub max_detached_per_device: usize,
    /// Frames the application may queue beyond a full retransmit window (a
    /// busy session whose device is away) before the session is closed.
    pub max_overflow_frames: usize,
    /// The same limit in payload bytes.
    pub max_overflow_bytes: usize,
}

impl SecureOptions {
    /// Shipping defaults: pairing closed, a five-second path timeout (longer
    /// than any client path timeout, so the client decides when a path is
    /// dead), a two-minute resume grace and a 25 ms tick.
    pub fn new(identity: DeviceIdentity) -> Self {
        Self {
            identity,
            policy: PairingPolicy::default(),
            psk: None,
            rekey: RekeyLimits::default(),
            path_timeout: Duration::from_secs(5),
            ack_delay_ms: 40,
            tick: Duration::from_millis(25),
            max_frame_bytes: DEFAULT_MAX_FRAME_BYTES,
            handshake_timeout: Duration::from_secs(10),
            restart_timeout: Duration::from_secs(5),
            resume_grace: Duration::from_secs(120),
            max_detached_per_device: 4,
            max_overflow_frames: 1024,
            max_overflow_bytes: 8 * 1024 * 1024,
        }
    }

    /// Enables PSK pairing with `psk`.
    pub fn with_psk(mut self, psk: [u8; TOKEN_LEN]) -> Self {
        self.psk = Some(psk);
        self.policy = self.policy.clone().allow_psk_pairing(true);
        self
    }

    /// Replaces the allowlist policy.
    pub fn with_policy(mut self, policy: PairingPolicy) -> Self {
        self.policy = policy;
        self
    }
}

/// One accepted secure session.
pub struct SessionHandle {
    /// Logical session id.
    pub session_id: SessionId,
    /// Authenticated device X25519 static key.
    pub device: [u8; KEY_LEN],
    /// Initial ticket. Fresh engines receive a rotated ticket in Welcome.
    pub ticket: ResumeTicket,
    /// Path handle for diagnostics.
    pub path: PathId,
    /// Decrypted frames from the client.
    pub frames: mpsc::Receiver<AppFrame>,
    commands: mpsc::UnboundedSender<SessionCommand>,
    closed: Arc<AtomicBool>,
    liveness: SessionLiveness,
    /// Changes on engine takeover, never on a continuing path switch.
    engine: watch::Receiver<u64>,
    /// Whether the client inflates compressed frames (ADR-211).
    peer_inflates: Arc<AtomicBool>,
}

impl SessionHandle {
    /// Queues one application frame for the client.
    pub fn send(&self, frame: AppFrame) -> Result<(), SecureError> {
        self.commands
            .send(SessionCommand::Frame(frame))
            .map_err(|_| SecureError::Closed)
    }

    /// Waits for the next decrypted frame.
    pub async fn recv(&mut self) -> Option<AppFrame> {
        self.frames.recv().await
    }

    /// Returns the next frame without waiting.
    pub fn try_recv(&mut self) -> Result<AppFrame, mpsc::error::TryRecvError> {
        self.frames.try_recv()
    }

    /// Observes whether the peer still has a path attached.
    ///
    /// A peer closing one path is not the end of the logical session: the
    /// session stays resumable and a failover path may attach a moment later.
    /// The application loop uses this to notice when every path is gone, which
    /// is the point at which the peer can no longer hear a response.
    pub fn liveness(&self) -> SessionLiveness {
        self.liveness.clone()
    }

    /// Closes the session and lets the peer reconcile.
    pub async fn close(self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.commands.send(SessionCommand::Close);
    }

    /// Splits the handle into a clonable sender and the received-frame stream.
    ///
    /// The daemon uses this to adapt the session to its existing socket loop:
    /// the sender stands in for the WebSocket sink and the receiver for the
    /// WebSocket stream. Both stay valid across a path switch because they are
    /// owned by the logical session, not by the socket that created them.
    pub fn into_parts(self) -> (SessionSender, mpsc::Receiver<AppFrame>) {
        (
            SessionSender {
                commands: self.commands,
                closed: self.closed,
                peer_inflates: self.peer_inflates,
                download_turn: Arc::default(),
                engine: self.engine,
            },
            self.frames,
        )
    }
}

/// A clonable, synchronous handle for queueing frames to a secure session.
#[derive(Clone, Debug)]
pub struct SessionSender {
    commands: mpsc::UnboundedSender<SessionCommand>,
    closed: Arc<AtomicBool>,
    peer_inflates: Arc<AtomicBool>,
    /// Held by the one [`Self::send_download`] call whose frame is on its way
    /// to the command loop or parked there.
    download_turn: Arc<tokio::sync::Mutex<()>>,
    /// Clones held by file readers stay bound to the requesting engine.
    engine: watch::Receiver<u64>,
}

impl SessionSender {
    /// Queues one application frame for the client.
    pub fn send(&self, frame: AppFrame) -> Result<(), SecureError> {
        self.commands
            .send(SessionCommand::Frame(frame))
            .map_err(|_| SecureError::Closed)
    }

    /// Queues one server-generated bulk frame (a thread page, the thread
    /// list, a replayed event), compressed before it is sealed when the
    /// client inflates and the frame is worth it (ADR-211).
    ///
    /// Only send through here what the daemon itself composed in bulk: never
    /// a live token delta, and never a frame that carries a credential, so a
    /// secret is never compressed together with text someone else chose.
    /// Ordering with [`Self::send`] is kept: both go down the same queue.
    /// Should an engine that does not inflate take the session over before
    /// the frame enters the retransmit window, the frame is inflated again
    /// there, so it never reaches that engine compressed.
    pub fn send_bulk(&self, frame: AppFrame) -> Result<(), SecureError> {
        let frame = if self.peer_inflates.load(Ordering::Relaxed) {
            crate::compress::deflate_frame(frame)
        } else {
            frame
        };
        self.send(frame)
    }

    /// Bind replies and downloads when processing the first input from a new engine.
    /// `index` counts application frames from zero, including pings, across all
    /// paths and takeovers. Older requests can still be queued at a reset.
    /// Returns true only when crossing the boundary. Readers keep their clones.
    pub fn refresh_engine(&mut self, index: u64) -> bool {
        if !self.engine.has_changed().unwrap_or(false) {
            return false;
        }
        // Check and acknowledge the same version, even across two quick resets.
        let mut next = self.engine.clone();
        if index < *next.borrow_and_update() {
            return false;
        }
        self.engine = next;
        true
    }

    /// Lets a reader stop before queueing more bytes for a departed client.
    /// Admission checks the binding again under the session lock.
    ///
    /// # Errors
    ///
    /// Returns [`SecureError::Closed`] after shutdown or [`SecureError::Replaced`]
    /// when a new engine has taken over since this reader started.
    pub fn check_engine(&self) -> Result<(), SecureError> {
        if self.closed.load(Ordering::SeqCst) {
            return Err(SecureError::Closed);
        }
        if self.engine.has_changed().map_err(|_| SecureError::Closed)? {
            return Err(SecureError::Replaced);
        }
        Ok(())
    }

    /// Queue a reply for this engine. Only use `bulk` for the server-generated
    /// pages listed on [`Self::send_bulk`]. The watch read lock covers the
    /// synchronous send so a reset cannot land between checking the requester
    /// and queueing its reply.
    ///
    /// # Errors
    ///
    /// Returns [`SecureError::Replaced`] for an obsolete reader or
    /// [`SecureError::Closed`] if the session has ended.
    pub fn send_reply(&self, text: String, bulk: bool) -> Result<(), SecureError> {
        let frame = AppFrame::text(text);
        let frame = if bulk && self.peer_inflates() {
            crate::compress::deflate_frame(frame)
        } else {
            frame
        };
        if self.closed.load(Ordering::SeqCst) {
            return Err(SecureError::Closed);
        }
        let engine = self.engine.borrow();
        if engine.has_changed() {
            return Err(SecureError::Replaced);
        }
        self.send(frame)
    }

    /// Sends one frame of a download (a workspace file, an attachment blob),
    /// waiting until the client has taken enough of what went before.
    ///
    /// Returns `Ok` once the frame is in the retransmit window, which it may
    /// fill only to [`crate::session::DOWNLOAD_WINDOW_BYTES`] and
    /// [`crate::session::DOWNLOAD_WINDOW_RECORDS`], counting everything not
    /// acknowledged yet. A waiting frame is held outside the overflow queue,
    /// so a slow or absent client never ends its session over a download.
    ///
    /// The frame follows everything queued before this call. Frames given to
    /// [`Self::send`] and [`Self::send_bulk`] while it waits go ahead of it.
    /// One call waits at a time; others, on any clone, take their turn after
    /// it. The frame is never compressed.
    ///
    /// Without a path the wait goes on until the client resumes or the resume
    /// grace ends the session. Dropping the future withdraws a frame that is
    /// still waiting; one admitted at that very moment is sent.
    ///
    /// # Errors
    ///
    /// - [`SecureError::Closed`]: the session ended.
    /// - [`SecureError::Replaced`]: a new engine took the session over before
    ///   the frame was admitted, and the frame was discarded. The session
    ///   itself is healthy: abandon the download, not the connection.
    /// - [`SecureError::Session`] or [`SecureError::Protocol`]: the frame is
    ///   over the frame limit or already compressed. Nothing was queued.
    pub async fn send_download(&self, frame: AppFrame) -> Result<(), SecureError> {
        if frame.payload.len() > DEFAULT_MAX_FRAME_BYTES {
            return Err(SessionError::FrameTooLarge {
                got: frame.payload.len(),
                max: DEFAULT_MAX_FRAME_BYTES,
            }
            .into());
        }
        // The engine may change while the frame waits, and the next one may
        // not inflate.
        if frame.compressed {
            return Err(SecureError::Protocol("a download frame is not compressed"));
        }
        let _turn = self.download_turn.lock().await;
        self.check_engine()?;
        let (admitted, outcome) = oneshot::channel();
        self.commands
            .send(SessionCommand::Download(ParkedDownload {
                frame,
                admitted,
                engine: self.engine.clone(),
            }))
            .map_err(|_| SecureError::Closed)?;
        tokio::select! {
            biased;
            outcome = outcome => outcome.unwrap_or(Err(SecureError::Closed)),
            // A command that races the end of the loop can stay in the
            // channel, unread, for as long as this sender lives.
            () = self.commands.closed() => Err(SecureError::Closed),
        }
    }

    /// Whether bulk frames are compressed for this client right now.
    pub fn peer_inflates(&self) -> bool {
        self.peer_inflates.load(Ordering::Relaxed)
    }

    /// Closes the session and lets the peer reconcile.
    pub fn close(&self) {
        self.closed.store(true, Ordering::SeqCst);
        let _ = self.commands.send(SessionCommand::Close);
    }
}

/// Observes whether a logical session still has a live path.
///
/// A peer that closes one path leaves the session resumable: a failover path
/// may attach before the old one is gone. [`Self::gone`] resolves only when
/// the session has had a path and then lost every one, which is the point at
/// which the peer can no longer receive a response.
#[derive(Clone)]
pub struct SessionLiveness {
    attached: watch::Receiver<bool>,
    ever_live: Arc<AtomicBool>,
}

impl SessionLiveness {
    /// Whether at least one path is attached right now.
    pub fn attached(&self) -> bool {
        *self.attached.borrow()
    }

    /// Resolves once the session had a path and every path has since detached.
    ///
    /// Waiting for the first attachment matters because the handle is built
    /// just before the path task starts; without it a caller that checks
    /// immediately would race the first attach and see a session that was
    /// never alive. A session whose only path detached before the caller
    /// subscribed has already published the change it would wait for, so the
    /// flag makes that case return instead of blocking forever. Cancel-safe.
    pub async fn gone(&mut self) {
        if !*self.attached.borrow() && self.ever_live.load(Ordering::SeqCst) {
            return;
        }
        while !*self.attached.borrow_and_update() {
            if self.attached.changed().await.is_err() {
                return;
            }
        }
        loop {
            if !*self.attached.borrow_and_update() {
                return;
            }
            if self.attached.changed().await.is_err() {
                return;
            }
        }
    }
}

/// Outcome of dialling `/secure` on one path.
pub enum AcceptOutcome {
    /// A brand-new logical session. The caller owns its application loop.
    New(SessionHandle),
    /// A new path attached to a session whose application loop is already
    /// running. Nothing else must be started: the existing loop survives a
    /// direct-to-relay failover.
    Resumed {
        /// Logical session id.
        session_id: SessionId,
    },
}

enum SessionCommand {
    Frame(AppFrame),
    Download(ParkedDownload),
    // FIFO boundary between output for the previous and new engine.
    Reset(ResumeTicket),
    Close,
}

/// One logical session and the channels its application loop owns.
struct SessionEndpoint {
    session: Arc<Mutex<ServerSession>>,
    frames: mpsc::Sender<AppFrame>,
    commands: mpsc::UnboundedSender<SessionCommand>,
    closed: Arc<AtomicBool>,
    notify: Arc<tokio::sync::Notify>,
    /// Tells the command loop, the only waiter, that an acknowledgement may
    /// have made room for a parked download frame. A signal sent while
    /// nothing waits is kept, and costs one needless check later.
    room: tokio::sync::Notify,
    /// Index of the first application frame belonging to the current engine.
    engine: watch::Sender<u64>,
    /// How many path tasks are currently attached. Failover may briefly hold
    /// two; a drop to zero means the peer has no way back to this session.
    live_paths: AtomicUsize,
    liveness: watch::Sender<bool>,
    /// Set by the first attached path; see [`SessionLiveness::gone`].
    ever_live: Arc<AtomicBool>,
}

/// Keeps one live-path count in the session for as long as its task runs.
///
/// Counted when the path is attached, not when its task first polls, so a
/// caller that subscribes to [`SessionLiveness`] can never race the first
/// attachment and wait forever for a "live" transition it missed.
struct LivePath {
    endpoint: Arc<SessionEndpoint>,
}

impl LivePath {
    fn new(endpoint: Arc<SessionEndpoint>) -> Self {
        endpoint.ever_live.store(true, Ordering::SeqCst);
        if endpoint.live_paths.fetch_add(1, Ordering::SeqCst) == 0 {
            endpoint.liveness.send_replace(true);
        }
        Self { endpoint }
    }
}

impl Drop for LivePath {
    fn drop(&mut self) {
        if self.endpoint.live_paths.fetch_sub(1, Ordering::SeqCst) == 1 {
            self.endpoint.liveness.send_replace(false);
        }
    }
}

type PairingHook = Arc<dyn Fn([u8; KEY_LEN]) -> Result<(), String> + Send + Sync>;
type PskConsumedHook = Arc<dyn Fn([u8; TOKEN_LEN]) -> Result<(), String> + Send + Sync>;

/// Where a link reached the daemon from, as the listener that took it saw
/// its peer.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum LinkOrigin {
    /// A loopback peer: this machine, or an SSH forward ending on it.
    Loopback,
    /// Anything else: a LAN or tailnet peer, or the relay.
    Remote,
}

/// A single ticket for all concurrent first flights of an engine. Only the
/// first proof commits it. A guard lives inside each bounded handshake future.
struct PendingOpen {
    device: [u8; KEY_LEN],
    mode: OpenMode,
    previous: Option<[u8; TOKEN_LEN]>,
    ticket: ResumeTicket,
    /// Only a ticketless first flight that has yet to prove its channel
    /// may give up a place. Smaller numbers arrived earlier.
    evictable_order: Option<u64>,
    waiters: usize,
}

struct Reservation {
    service: Arc<SecureService>,
    ticket: ResumeTicket,
}

impl Drop for Reservation {
    fn drop(&mut self) {
        let mut pending = self
            .service
            .pending
            .lock()
            .unwrap_or_else(|e| e.into_inner());
        let id = &self.ticket.session_id;
        // A later generation may already have reserved this id.
        if let Some(entry) = pending.get_mut(id)
            && entry.ticket == self.ticket
        {
            entry.waiters -= 1;
            if entry.waiters == 0 {
                pending.remove(id);
            }
        }
    }
}

/// Waiting for the final proof or ready to commit a two-round-trip open.
struct PreparedOpen {
    plan: OpenPlan,
    path: ServerPath,
    link: Box<dyn Link>,
    one_rtt: bool,
}

struct OpenPlan {
    device: [u8; KEY_LEN],
    previous: Option<[u8; TOKEN_LEN]>,
    ticket: ResumeTicket,
    mode: OpenMode,
    recv_next: u64,
    send_next: u64,
    reservation: Option<Reservation>,
    /// Whether the two-round-trip `Open` record said its engine inflates
    /// compressed frames (ADR-211). `None` for a one-round-trip open, whose
    /// proof record says it instead.
    open_inflates: Option<bool>,
    /// The session before a two-round-trip handshake was answered, to judge
    /// a 2.7.0 client's `Open` by.
    legacy_mark: Option<LegacyMark>,
}

/// The daemon's secure transport service.
pub struct SecureService {
    options: SecureOptions,
    policy: RwLock<PairingPolicy>,
    /// Current one-time pairing secret, consumed by the first successful pair.
    psk: RwLock<Option<[u8; TOKEN_LEN]>>,
    /// Whether the current secret pairs only over a loopback link: an SSH
    /// pairing (ADR-142) is meant for the forward that ends on this machine,
    /// never for a LAN listener that happens to be on.
    psk_loopback_only: std::sync::atomic::AtomicBool,
    /// Optional file the allowlist is mirrored to, so pairings survive restart.
    allowlist_path: RwLock<Option<std::path::PathBuf>>,
    pairing_hook: RwLock<Option<PairingHook>>,
    psk_consumed_hook: RwLock<Option<PskConsumedHook>>,
    sessions: Mutex<HashMap<SessionId, Arc<SessionEndpoint>>>,
    /// Bounded table of in-flight new engines awaiting proof.
    pending: Mutex<HashMap<SessionId, PendingOpen>>,
    next_reservation: std::sync::atomic::AtomicU64,
    next_path: AtomicU32,
    started: Instant,
    /// Timer wake-ups across every path task, for diagnostics and tests.
    timer_wakes: std::sync::atomic::AtomicU64,
    /// While set, every path is cut and no new one attaches; see
    /// [`SecureService::hold_paths`].
    paths_held: AtomicBool,
}

impl SecureService {
    /// Creates a service from `options`.
    pub fn new(options: SecureOptions) -> Self {
        let policy = RwLock::new(options.policy.clone());
        let psk = RwLock::new(options.psk);
        Self {
            options,
            policy,
            psk,
            psk_loopback_only: std::sync::atomic::AtomicBool::new(false),
            allowlist_path: RwLock::new(None),
            pairing_hook: RwLock::new(None),
            psk_consumed_hook: RwLock::new(None),
            sessions: Mutex::new(HashMap::new()),
            pending: Mutex::new(HashMap::new()),
            next_reservation: std::sync::atomic::AtomicU64::new(0),
            next_path: AtomicU32::new(1),
            started: Instant::now(),
            timer_wakes: std::sync::atomic::AtomicU64::new(0),
            paths_held: AtomicBool::new(false),
        }
    }

    /// Called with the sessions registry locked. Checking the registry and
    /// reserving a ticket must be atomic with respect to a sibling's proof.
    fn reserve(
        self: &Arc<Self>,
        session_id: SessionId,
        device: [u8; KEY_LEN],
        mode: OpenMode,
        previous: Option<[u8; TOKEN_LEN]>,
        proven: bool,
        pending: &mut HashMap<SessionId, PendingOpen>,
    ) -> Result<Reservation, RejectReason> {
        let ticket = if let Some(entry) = pending.get_mut(&session_id) {
            if entry.device != device || entry.mode != mode || entry.previous != previous {
                return Err(RejectReason::BadHandshake);
            }
            entry.waiters += 1;
            if proven {
                entry.evictable_order = None;
            }
            entry.ticket
        } else {
            let own = pending.values().filter(|p| p.device == device);
            let evict = if own.clone().count() >= self.options.max_detached_per_device.max(1) {
                // Message 1 alone can never push out a real dial. At capacity
                // answer it with the two-round-trip handshake instead.
                if !proven {
                    return Err(RejectReason::Busy);
                }
                let (_, id) = own
                    .filter_map(|p| Some((p.evictable_order?, p.ticket.session_id)))
                    .min_by_key(|(order, _)| *order)
                    .ok_or(RejectReason::Busy)?;
                Some(id)
            } else {
                None
            };
            let mut token = [0; TOKEN_LEN];
            getrandom::fill(&mut token).map_err(|_| RejectReason::BadHandshake)?;
            if let Some(id) = evict {
                pending.remove(&id);
            }
            let ticket = ResumeTicket { session_id, token };
            pending.insert(
                session_id,
                PendingOpen {
                    device,
                    mode,
                    previous,
                    ticket,
                    evictable_order: (!proven && previous.is_none())
                        .then(|| self.next_reservation.fetch_add(1, Ordering::Relaxed)),
                    waiters: 1,
                },
            );
            ticket
        };
        Ok(Reservation {
            service: Arc::clone(self),
            ticket,
        })
    }

    /// Cuts every attached path and refuses new ones while `held`, without
    /// closing any logical session: the same detach a dropped network makes,
    /// through the same path tasks and liveness, so a session stays
    /// resumable and resumes once the hold is lifted. For tests of what an
    /// application does while its peer has no path.
    #[doc(hidden)]
    pub fn hold_paths(&self, held: bool) {
        self.paths_held.store(held, Ordering::SeqCst);
        if held {
            let sessions = self
                .sessions
                .lock()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            for endpoint in sessions.values() {
                endpoint.notify.notify_waiters();
            }
        }
    }

    /// How many paths are attached across every session now.
    #[doc(hidden)]
    pub fn attached_paths(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .values()
            .map(|endpoint| endpoint.live_paths.load(Ordering::SeqCst))
            .sum()
    }

    /// How many times path tasks woke on a timer rather than on a packet or a
    /// queued frame. An idle path wakes only for its idle cut (ADR-127).
    pub fn path_timer_wakes(&self) -> u64 {
        self.timer_wakes.load(Ordering::Relaxed)
    }

    /// The effective options.
    pub fn options(&self) -> &SecureOptions {
        &self.options
    }

    /// The daemon's public identity, for a pairing payload.
    pub fn public_identity(&self) -> crate::keys::DevicePublicIdentity {
        self.options.identity.public()
    }

    /// Adds a device key to the allowlist (after an out-of-band pairing).
    pub fn allow(&self, key: [u8; KEY_LEN]) {
        self.policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .allow(key);
        self.persist_allowlist();
    }

    /// Revokes a device key immediately and drops its live sessions.
    ///
    /// This is what a `DeviceRevoked` control frame from connect calls. It
    /// removes the key from the allowlist and marks every session owned by it
    /// closed, so path tasks stop retransmitting and the application loop ends.
    pub fn revoke(&self, key: [u8; KEY_LEN]) {
        self.policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .revoke(key);
        self.close_device_sessions(key);
    }

    /// Ends a grant and its sessions without reporting an explicit removal.
    pub fn unpair(&self, key: [u8; KEY_LEN]) {
        let mut policy = self.policy.write().unwrap_or_else(|e| e.into_inner());
        if !policy.is_allowed(&key) && !policy.is_revoked(&key) {
            return;
        }
        policy.unpair(key);
        drop(policy);
        self.close_device_sessions(key);
    }

    /// Whether a person removed this device since its last pairing.
    pub fn is_revoked(&self, key: &[u8; KEY_LEN]) -> bool {
        self.policy
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .is_revoked(key)
    }

    fn close_device_sessions(&self, key: [u8; KEY_LEN]) {
        self.persist_allowlist();
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions.retain(|_, endpoint| {
            let matches = lock(&endpoint.session).device == Some(key);
            if matches {
                endpoint.closed.store(true, Ordering::SeqCst);
                endpoint.notify.notify_waiters();
            }
            !matches
        });
    }

    fn policy_snapshot(&self) -> PairingPolicy {
        self.policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone()
    }

    /// Whether `key` may attach right now.
    pub fn is_allowed(&self, key: &[u8; KEY_LEN]) -> bool {
        self.policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .is_allowed(key)
    }

    /// Every currently allowed device key, for diagnostics and persistence.
    pub fn allowed_devices(&self) -> Vec<[u8; KEY_LEN]> {
        self.policy
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .allowed_keys()
            .collect()
    }

    /// Installs a one-time pairing secret.
    ///
    /// A live secret opens PSK pairing: an unknown device that proves
    /// possession of it may pair. [`Self::clear_psk`] and a successful
    /// [`Self::consume_psk`] close the window again, so a stale secret cannot
    /// keep admitting devices after it is gone.
    pub fn set_psk(&self, psk: [u8; TOKEN_LEN]) {
        self.arm_psk(psk, false);
    }

    /// Installs a one-time pairing secret that pairs only a device whose link
    /// reached this machine over loopback ([`LinkOrigin::Loopback`]). Over any
    /// other link a device presenting it is refused as not paired, and the
    /// secret stays armed for the loopback one.
    pub fn set_loopback_psk(&self, psk: [u8; TOKEN_LEN]) {
        self.arm_psk(psk, true);
    }

    /// Whether the armed secret pairs over loopback links only.
    pub fn psk_is_loopback_only(&self) -> bool {
        self.psk_loopback_only.load(Ordering::SeqCst)
    }

    fn arm_psk(&self, psk: [u8; TOKEN_LEN], loopback_only: bool) {
        self.psk_loopback_only
            .store(loopback_only, Ordering::SeqCst);
        *self
            .psk
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(psk);
        self.policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_psk_pairing(true);
    }

    /// Removes the current pairing secret (rotation or expiry) and closes PSK
    /// pairing.
    pub fn clear_psk(&self) {
        self.psk_loopback_only.store(false, Ordering::SeqCst);
        *self
            .psk
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = None;
        self.policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_psk_pairing(false);
    }

    /// Atomically consumes the pairing secret if it is still `used`.
    ///
    /// Returns `true` for exactly one caller: the first to present the live
    /// secret. A second handshake that started with the same secret (it took a
    /// snapshot before the first finished) gets `false` and must be rejected.
    /// The consumed hook runs before `true` is returned, so a durable record of
    /// the secret can be invalidated before the device is authorised. A hook
    /// that fails returns `false` too: the secret stays consumed and the
    /// pairing is refused. If the hook could not delete the pairing file it
    /// marks it consumed, so the watcher will not arm it again after a restart
    /// (best effort: the marker write can itself fail, which the hook logs).
    pub fn consume_psk(&self, used: &[u8; TOKEN_LEN]) -> bool {
        use subtle::ConstantTimeEq as _;
        let consumed = {
            let mut guard = self
                .psk
                .write()
                .unwrap_or_else(|poisoned| poisoned.into_inner());
            match guard.as_ref() {
                Some(current) if bool::from(current.ct_eq(used)) => {
                    *guard = None;
                    true
                }
                _ => false,
            }
        };
        if !consumed {
            return false;
        }
        // The window closes with the secret, even while a durable invalidation
        // is in flight.
        self.policy
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .set_psk_pairing(false);
        let hook = self
            .psk_consumed_hook
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(hook) = hook
            && let Err(error) = hook(*used)
        {
            tracing::warn!(
                %error,
                "the one-time pairing secret was consumed but its durable record could not be invalidated; refusing the pairing"
            );
            return false;
        }
        true
    }

    /// Registers a hook run with the used secret when the one-time secret is
    /// consumed, before the device is allowed.
    ///
    /// The daemon uses it to delete the `direct-pairing.json` that carried the
    /// secret, so a restart cannot re-arm a used QR. A hook error refuses the
    /// pairing: it must not report success while the durable record survives.
    pub fn set_psk_consumed_hook(
        &self,
        hook: Arc<dyn Fn([u8; TOKEN_LEN]) -> Result<(), String> + Send + Sync>,
    ) {
        *self
            .psk_consumed_hook
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    }

    /// Registers a hook run when a device pairs through the one-time secret,
    /// after the secret is consumed and before the device is allowed.
    ///
    /// The daemon uses it to record the new device's scopes and provenance. A
    /// hook error refuses the pairing: a device whose authorisation could not
    /// be recorded must not end up on the allowlist as a phantom that is
    /// forbidden on every request.
    pub fn set_pairing_hook(
        &self,
        hook: Arc<dyn Fn([u8; KEY_LEN]) -> Result<(), String> + Send + Sync>,
    ) {
        *self
            .pairing_hook
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(hook);
    }

    fn paired_through_psk(&self, used: Option<[u8; TOKEN_LEN]>, device: [u8; KEY_LEN]) -> bool {
        let Some(used) = used else { return false };
        if !self.consume_psk(&used) {
            return false;
        }
        let hook = self
            .pairing_hook
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        if let Some(hook) = hook
            && let Err(error) = hook(device)
        {
            tracing::warn!(
                %error,
                "the paired device could not be recorded; refusing the pairing"
            );
            return false;
        }
        self.allow(device);
        true
    }

    /// The current pairing secret, when pairing is open.
    pub fn psk(&self) -> Option<[u8; TOKEN_LEN]> {
        *self
            .psk
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// Mirrors the allowlist to `path` on every change.
    pub fn set_allowlist_path(&self, path: impl Into<std::path::PathBuf>) {
        *self
            .allowlist_path
            .write()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(path.into());
        self.persist_allowlist();
    }

    fn persist_allowlist(&self) {
        let path = self
            .allowlist_path
            .read()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .clone();
        let Some(path) = path else { return };
        let body = self
            .allowed_devices()
            .into_iter()
            .map(hex::encode)
            .collect::<Vec<_>>()
            .join("\n");
        if let Err(error) = crate::keys::write_secret_file(&path, body.as_bytes()) {
            tracing::warn!(%error, "could not persist the paired-device allowlist");
        }
    }

    /// Device keys that own a live logical session right now.
    pub fn connected_devices(&self) -> Vec<[u8; KEY_LEN]> {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        let mut keys: Vec<[u8; KEY_LEN]> = sessions
            .values()
            .filter_map(|endpoint| lock(&endpoint.session).device)
            .collect();
        keys.sort_unstable();
        keys.dedup();
        keys
    }

    /// Number of live logical sessions.
    pub fn session_count(&self) -> usize {
        self.sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .len()
    }

    /// Number of paths currently attached to the logical session `session_id`,
    /// or `None` when no such session is registered.
    ///
    /// Zero means every path has detached and the session is resumable until
    /// its grace runs out.
    pub fn attached_path_count(&self, session_id: &SessionId) -> Option<usize> {
        let sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions
            .get(session_id)
            .map(|endpoint| lock(&endpoint.session).attached.len())
    }

    /// Runs the handshake and the first `Open`/`Welcome` exchange, then either
    /// returns a handle for a new logical session or attaches another path to
    /// an existing one.
    ///
    /// A resumed path deliberately returns no handle: the application loop that
    /// owns the original session keeps running, so a direct-to-relay failover
    /// never restarts `Hello` or replays application state.
    ///
    /// Initial handshakes are bounded by `SecureOptions::handshake_timeout`.
    /// A relay's final proof has a separate bounded wait after Welcome.
    pub async fn accept(
        self: &Arc<Self>,
        link: Box<dyn Link>,
    ) -> Result<AcceptOutcome, SecureError> {
        self.accept_from(link, LinkOrigin::Remote).await
    }

    /// [`Self::accept`] for a link whose origin the caller knows. Only a
    /// [`LinkOrigin::Loopback`] link may pair through a secret armed with
    /// [`Self::set_loopback_psk`].
    pub async fn accept_from(
        self: &Arc<Self>,
        link: Box<dyn Link>,
        origin: LinkOrigin,
    ) -> Result<AcceptOutcome, SecureError> {
        self.accept_with_initial_packet(link, origin, None).await
    }

    /// Like [`Self::accept_from`], optionally seeded with the first handshake
    /// packet carried on the HTTP WebSocket upgrade header (ADR-178).
    pub async fn accept_with_initial_packet(
        self: &Arc<Self>,
        link: Box<dyn Link>,
        origin: LinkOrigin,
        initial_packet: Option<Vec<u8>>,
    ) -> Result<AcceptOutcome, SecureError> {
        // The relay forwards Open before the client's first Noise packet.
        // Match the slow-link browser budget even if these arrive far apart.
        let initial_wait = if link.is_relay() {
            self.options.handshake_timeout.max(Duration::from_secs(20))
        } else {
            self.options.handshake_timeout
        };
        let deadline = Instant::now() + initial_wait;
        let prepared =
            tokio::time::timeout_at(deadline, self.prepare_open(link, origin, initial_packet))
                .await
                .map_err(|_| SecureError::Link("handshake timed out".into()))??;

        // Only a known device on a relay can reach this longer wait. A
        // Welcome behind a sibling's replay can take most of the browser's
        // 20 s dial budget. The proof must still arrive and authenticate
        // before the session or its application loop can be installed.
        let resume = prepared.one_rtt && prepared.plan.previous.is_some();
        let deadline = if prepared.one_rtt && prepared.link.is_relay() {
            Instant::now() + self.options.handshake_timeout.max(Duration::from_secs(30))
        } else if resume {
            Instant::now() + self.options.handshake_timeout
        } else {
            deadline
        };
        if resume {
            // An existing application loop need not wait on the new path.
            let session_id = prepared.plan.ticket.session_id;
            let service = Arc::clone(self);
            tokio::spawn(async move {
                let _ = tokio::time::timeout_at(deadline, service.finish_open(prepared)).await;
            });
            return Ok(AcceptOutcome::Resumed { session_id });
        }
        tokio::time::timeout_at(deadline, self.finish_open(prepared))
            .await
            .map_err(|_| SecureError::Link("handshake timed out".into()))?
    }

    async fn prepare_open(
        self: &Arc<Self>,
        mut link: Box<dyn Link>,
        origin: LinkOrigin,
        initial_packet: Option<Vec<u8>>,
    ) -> Result<PreparedOpen, SecureError> {
        // A held service takes no path: the link drops as an unreachable
        // network's would, and the client tries again later.
        if self.paths_held.load(Ordering::SeqCst) {
            return Err(SecureError::Link("paths are held".into()));
        }
        let first = match initial_packet {
            Some(packet) => packet,
            None => {
                let Some(packet) = link
                    .recv_packet()
                    .await
                    .map_err(|error| SecureError::Link(error.to_string()))?
                else {
                    return Err(SecureError::Closed);
                };
                packet
            }
        };
        let packet = Packet::decode(&first)?;
        if packet.kind != PacketKind::Handshake {
            let _ = reject(&mut *link, packet.session_id, RejectReason::BadHandshake).await;
            return Err(SecureError::Protocol("first packet was not a handshake"));
        }
        let session_id = packet.session_id;
        // A device that reached this point through the one-time secret is only
        // provisional: IKpsk2 mixes the PSK into the responder's message 2, so
        // message 1 proves nothing about the secret. Possession is proven by
        // the first transport record decrypting under the PSK-derived keys,
        // and only then is the secret consumed and the device allowed.
        let (mut path, device, provisional_psk, msg1_payload) =
            self.handshake(&mut *link, session_id, packet.body).await?;

        // Plain `Noise_IK` clients may piggyback `Control::Open` inside
        // message 1 so `Control::Welcome` travels back inside message 2 in a
        // single RTT (ADR-178). `IKpsk2` never uses this path because message 1
        // does not prove possession of the PSK.
        let piggybacked_open = if provisional_psk.is_none() && !path.used_psk() {
            decode_handshake_open(&msg1_payload)
        } else {
            None
        };

        // At capacity, ask for proof using the same empty handshake
        // response as an older daemon. A replay cannot answer it. Recheck
        // the table under the sessions lock when the encrypted Open arrives.
        let quick = if let Some(Control::Open {
            token,
            recv_next,
            send_next,
            mode,
        }) = piggybacked_open
        {
            if let Err(reason) = self.policy_snapshot().authorize(&device, false) {
                let _ = reject(&mut *link, session_id, reason).await;
                return Err(SecureError::Rejected(reason));
            }
            match self.plan_open(
                session_id,
                device,
                token,
                (recv_next, send_next),
                mode,
                false,
            ) {
                Err(RejectReason::Busy) => None,
                planned => Some((mode, planned)),
            }
        } else {
            None
        };

        let mut legacy_mark = None;
        let (mode, planned, one_rtt, open_inflates) = match quick {
            Some((mode, planned)) => (mode, planned, true, None),
            None => {
                // 2.7.0 client, IKpsk2 pairing, or proof before reservation.
                // Read before the answer leaves: the client takes its
                // positions only after it arrives.
                legacy_mark = self.legacy_mark(&session_id, &device);
                let reply = path.finish_handshake(&[])?;
                send_handshake(&mut *link, session_id, reply).await?;

                // The first encrypted record must be `Open`: it binds this
                // fresh Noise channel to the logical session and carries the
                // resume token.
                let Some(bytes) = link
                    .recv_packet()
                    .await
                    .map_err(|error| SecureError::Link(error.to_string()))?
                else {
                    return Err(SecureError::Closed);
                };
                let packet = Packet::decode(&bytes)?;
                if packet.kind != PacketKind::Record {
                    return Err(SecureError::Protocol("expected an encrypted Open record"));
                }
                // Any failure to open the first record is refused the same way,
                // whether the device is allowed or not, so a failed `Open`
                // cannot tell an allowed key from an unknown one. Nothing is
                // consumed or allowed.
                let Ok(plaintext) = path.open(&packet.body) else {
                    let _ = reject(&mut *link, session_id, RejectReason::NotPaired).await;
                    return Err(SecureError::Rejected(RejectReason::NotPaired));
                };
                let record = Record::decode_plaintext(&plaintext)?;
                if record.kind != RecordKind::Control {
                    return Err(SecureError::Protocol("expected an Open control record"));
                }
                let Control::Open {
                    token,
                    recv_next,
                    send_next,
                    mode,
                } = Control::decode(&record.payload)?
                else {
                    return Err(SecureError::Protocol("expected an Open control record"));
                };
                // A client never sends the secret together with a resume
                // ticket. Refuse before pairing, so a bogus token cannot burn
                // the secret and allow a device whose session then fails.
                if provisional_psk.is_some() && token.is_some() {
                    let _ = reject(&mut *link, session_id, RejectReason::NotPaired).await;
                    return Err(SecureError::Rejected(RejectReason::NotPaired));
                }
                // Read the policy afresh: a revoke that landed during the
                // handshake must not be missed.
                let policy = self.policy_snapshot();
                match policy.authorize(&device, provisional_psk.is_some()) {
                    Ok(true) => {
                        // A loopback-only secret never pairs a device that came
                        // in over the network, and it stays armed for the one
                        // that will.
                        let refused_here =
                            origin != LinkOrigin::Loopback && self.psk_is_loopback_only();
                        if refused_here || !self.paired_through_psk(provisional_psk, device) {
                            let _ = reject(&mut *link, session_id, RejectReason::NotPaired).await;
                            return Err(SecureError::Rejected(RejectReason::NotPaired));
                        }
                    }
                    // An already-allowed device leaves the secret armed even
                    // when it presents the right one: only a new device
                    // consumes it.
                    Ok(false) => {}
                    Err(reason) => {
                        let _ = reject(&mut *link, session_id, reason).await;
                        return Err(SecureError::Rejected(reason));
                    }
                }
                let planned = self.plan_open(
                    session_id,
                    device,
                    token,
                    (recv_next, send_next),
                    mode,
                    true,
                );
                (mode, planned, false, Some(record.inflates))
            }
        };

        let (mut plan, welcome, ack, bits) = match planned {
            Ok(plan) => plan,
            Err(reason) => {
                // A 2.7.0 client that got its ticket on another path reads
                // any reject as the end of the session. Its ticketless
                // sibling lost a race, so close only that socket, as the
                // 2.7.0 daemon did: the path is dialled again with the ticket.
                if mode != OpenMode::Legacy || reason != RejectReason::BadHandshake {
                    let _ = reject(&mut *link, session_id, reason).await;
                }
                return Err(if reason == RejectReason::SessionExpired {
                    SecureError::NotPaired
                } else {
                    SecureError::Rejected(reason)
                });
            }
        };
        plan.open_inflates = open_inflates;
        plan.legacy_mark = legacy_mark;
        if one_rtt {
            let reply = path.finish_handshake(&encode_handshake_welcome(&welcome, ack, bits))?;
            send_handshake(&mut *link, session_id, reply).await?;
        }
        Ok(PreparedOpen {
            plan,
            path,
            link,
            one_rtt,
        })
    }

    /// Where the session of `device` stands now, if there is one.
    fn legacy_mark(&self, session_id: &SessionId, device: &[u8; KEY_LEN]) -> Option<LegacyMark> {
        let sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        let session = lock(&sessions.get(session_id)?.session);
        (session.device.as_ref() == Some(device)).then(|| session.legacy_mark())
    }

    /// Message 1 can be replayed. Promise a ticket and positions without
    /// changing any live session until the initiator proves the new channel.
    fn plan_open(
        self: &Arc<Self>,
        session_id: SessionId,
        device: [u8; KEY_LEN],
        presented: Option<[u8; TOKEN_LEN]>,
        (recv_next, send_next): (u64, u64),
        mode: OpenMode,
        proven: bool,
    ) -> Result<(OpenPlan, Control, u64, u32), RejectReason> {
        let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
        self.evict_stale(&mut sessions, self.now_ms());
        // A faster redial can present the ticket from a sibling's Welcome
        // before that sibling's proof arrives. Join the same reservation so
        // either proof can win, including when the first socket was lost.
        use subtle::ConstantTimeEq as _;
        let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
        let (mode, previous) = match (mode, presented, pending.get_mut(&session_id)) {
            (OpenMode::Continuing(id), Some(token), Some(entry))
                if entry.device == device
                    && entry.mode == OpenMode::Fresh(id)
                    && bool::from(entry.ticket.token.ct_eq(&token)) =>
            {
                // A sibling presented the newly issued ticket.
                entry.evictable_order = None;
                (entry.mode, entry.previous)
            }
            _ => (mode, presented),
        };
        let mut positions = (1, 1);
        let mut ack = (0, 0);
        let replace = match (sessions.get(&session_id), previous) {
            (Some(endpoint), Some(token)) => {
                let session = lock(&endpoint.session);
                if !session.token_matches(&token) || session.device != Some(device) {
                    return Err(RejectReason::SessionExpired);
                }
                let replace = session.validate_open(recv_next, send_next, mode)?;
                if !replace {
                    positions = session.layer.resume_state();
                    ack = session.ack_state();
                }
                replace
            }
            (None, Some(_)) => return Err(RejectReason::SessionExpired),
            (Some(_), None) => return Err(RejectReason::BadHandshake),
            (None, None) if matches!(mode, OpenMode::Continuing(_)) => {
                return Err(RejectReason::SessionExpired);
            }
            (None, None) => true,
        };
        // Rotate on takeover. Even a delayed Fresh from the previous engine
        // can then neither reclaim the session nor reset the new window.
        let reservation = replace
            .then(|| self.reserve(session_id, device, mode, previous, proven, &mut pending))
            .transpose()?;
        let ticket = match &reservation {
            Some(r) => r.ticket,
            None => ResumeTicket {
                session_id,
                token: previous.ok_or(RejectReason::SessionExpired)?,
            },
        };
        let welcome = Control::Welcome {
            token: ticket.token,
            recv_next: positions.0,
            send_next: positions.1,
        };
        Ok((
            OpenPlan {
                device,
                previous,
                ticket,
                mode,
                recv_next,
                send_next,
                reservation,
                open_inflates: None,
                legacy_mark: None,
            },
            welcome,
            ack.0,
            ack.1,
        ))
    }

    /// Both handshake forms commit through this path. A 2-RTT Open was
    /// already authenticated under the transport keys.
    async fn finish_open(
        self: &Arc<Self>,
        prepared: PreparedOpen,
    ) -> Result<AcceptOutcome, SecureError> {
        let PreparedOpen {
            plan,
            mut path,
            link,
            one_rtt,
        } = prepared;
        let OpenPlan {
            device,
            previous,
            ticket,
            mode,
            recv_next,
            send_next,
            reservation,
            open_inflates,
            legacy_mark,
        } = plan;
        let session_id = ticket.session_id;
        let mut link: Box<dyn Link> = Box::new(BoundedWrites {
            inner: link,
            timeout: self.options.path_timeout * 2,
        });
        let proof = if one_rtt {
            let bytes = link
                .recv_packet()
                .await
                .map_err(|e| SecureError::Link(e.to_string()))?
                .ok_or(SecureError::Closed)?;
            let packet = Packet::decode(&bytes)?;
            if packet.kind != PacketKind::Record || packet.session_id != session_id {
                return Err(SecureError::Protocol("expected encrypted proof"));
            }
            let Ok(mut plaintext) = path.open(&packet.body) else {
                let _ = reject(&mut *link, session_id, RejectReason::NotPaired).await;
                return Err(SecureError::Rejected(RejectReason::NotPaired));
            };
            let record = Record::decode_plaintext(&plaintext);
            plaintext.fill(0);
            Some(record?)
        } else {
            None
        };
        if self.paths_held.load(Ordering::SeqCst) {
            return Err(SecureError::Link("paths are held".into()));
        }
        if let Err(reason) = self.policy_snapshot().authorize(&device, false) {
            let _ = reject(&mut *link, session_id, reason).await;
            return Err(SecureError::Rejected(reason));
        }
        // What the attaching engine said about compressed frames (ADR-211):
        // the proof of a one-round-trip open, or the two-round-trip `Open`.
        // An engine from before ADR-211 leaves the byte zero.
        let inflates = proof
            .as_ref()
            .map(|record| record.inflates)
            .or(open_inflates)
            .unwrap_or(false);

        let now = self.now_ms();
        let path_id = self.next_path.fetch_add(1, Ordering::Relaxed);
        let mut app_channels = None;
        let mut unclear = false;
        let attached = 'attach: {
            let mut sessions = self.sessions.lock().unwrap_or_else(|e| e.into_inner());
            self.evict_stale(&mut sessions, now);
            let mut pending = self.pending.lock().unwrap_or_else(|e| e.into_inner());
            let winner = reservation.is_some()
                && pending
                    .get(&session_id)
                    .is_some_and(|entry| entry.ticket == ticket);
            let endpoint = if let Some(existing) = sessions.get(&session_id) {
                Arc::clone(existing)
            } else if winner && previous.is_none() {
                let mut session = ServerSession::with_token(session_id, ticket.token, now);
                session.set_device(device);
                let (frames, frames_rx) = mpsc::channel(256);
                let (commands, commands_rx) = mpsc::unbounded_channel();
                // Subscribed before the session is reachable, so a takeover
                // that follows at once still counts as one for this handle.
                let (engine, engine_rx) = watch::channel(0);
                app_channels = Some((frames_rx, commands_rx, engine_rx));
                Arc::new(SessionEndpoint {
                    session: Arc::new(Mutex::new(session)),
                    frames,
                    commands,
                    closed: Arc::new(AtomicBool::new(false)),
                    notify: Arc::new(tokio::sync::Notify::new()),
                    room: tokio::sync::Notify::new(),
                    engine,
                    live_paths: AtomicUsize::new(0),
                    liveness: watch::channel(false).0,
                    ever_live: Arc::new(AtomicBool::new(false)),
                })
            } else {
                break 'attach None;
            };
            let mut guard = lock(&endpoint.session);
            // The winning proof rotates the ticket. Siblings must match that
            // committed ticket, even if the session was evicted and recreated.
            let expected = if winner {
                previous.unwrap_or(ticket.token)
            } else {
                ticket.token
            };
            if guard.device != Some(device) || !guard.token_matches(&expected) {
                break 'attach None;
            }
            // An engine that cannot inflate (a downgrade restoring a saved
            // ticket) must never be sent a compressed record still waiting
            // for an acknowledgement. Refuse the resume and end the session:
            // the client opens a fresh one and asks again (ADR-211).
            if !inflates && guard.would_replay_compressed(recv_next, mode) {
                endpoint.closed.store(true, Ordering::SeqCst);
                endpoint.notify.notify_waiters();
                break 'attach None;
            }
            if mode == OpenMode::Legacy && app_channels.is_none() {
                match guard.judge_legacy_open(recv_next, send_next, legacy_mark) {
                    LegacyOpen::Owner => {}
                    // Request ids start again in a restarted 2.7.0 client,
                    // and it cannot be told of a new ticket for this session
                    // without losing its sibling paths. As expired, it opens
                    // a session of its own at once, where no reply, stream
                    // or watch of its predecessor can reach it. A path still
                    // attached may be another window's: that one is left be.
                    LegacyOpen::Other => {
                        guard.superseded = true;
                        drop(guard);
                        self.evict_stale(&mut sessions, now);
                        break 'attach None;
                    }
                    LegacyOpen::Unclear => {
                        unclear = true;
                        break 'attach None;
                    }
                }
            }
            if winner {
                pending.remove(&session_id);
                guard.token = ticket.token;
                if previous.is_some() {
                    // Queue the boundary under the same lock as the reset.
                    // Even output still waiting in the command queue or
                    // overflow must never enter the new sequence window.
                    // Invalidate readers before the FIFO boundary. Any
                    // in-flight send_reply must precede Reset.
                    endpoint.engine.send_replace(guard.delivered_frames);
                    let _ = endpoint.commands.send(SessionCommand::Reset(ticket));
                }
            }
            let attach = guard.attach_with_mode(path_id, recv_next, send_next, now, mode)?;
            guard.set_active_relay(link.is_relay());
            guard.note_peer_inflates(inflates);
            // The position a resume reports acknowledges records too.
            endpoint.room.notify_one();
            if attach.detached_others {
                endpoint.notify.notify_waiters();
            }
            let (ack, bits) = guard.ack_state();
            let replay = guard.send_batch(now, true);
            drop(guard);
            if app_channels.is_some() {
                sessions.insert(session_id, Arc::clone(&endpoint));
            }
            Some((endpoint, attach.welcome, ack, bits, replay))
        };
        drop(reservation);
        let Some((endpoint, welcome, ack, bits, replay)) = attached else {
            if unclear {
                // Only the client knows which it is. With another path
                // carrying the session, a 2.7.0 client just dials this one
                // again from its current positions; without one it takes the
                // bare close for an expired ticket and starts afresh.
                return Err(SecureError::Protocol("ambiguous legacy resume"));
            }
            let _ = reject(&mut *link, session_id, RejectReason::SessionExpired).await;
            return Err(SecureError::NotPaired);
        };

        let live_path = LivePath::new(Arc::clone(&endpoint));
        let service = Arc::clone(self);
        let path_endpoint = Arc::clone(&endpoint);
        // Keep all post-commit writes in the path task. Cancellation of the
        // handshake can no longer strand a registered session without a loop.
        tokio::spawn(async move {
            let _live = live_path;
            let endpoint = path_endpoint;
            let started = async {
                if !one_rtt {
                    let mut reply = Record::control(&welcome);
                    reply.ack = ack;
                    reply.ack_bits = bits;
                    send_record(&mut path, &mut *link, session_id, reply)
                        .await
                        .ok()?;
                }
                send_batch(&mut path, &mut *link, session_id, replay, ack, bits)
                    .await
                    .ok()?;
                if let Some(record) = proof {
                    let mut idle_since = now;
                    if !service
                        .handle_record(
                            &endpoint.session,
                            path_id,
                            &mut path,
                            &mut *link,
                            &endpoint.frames,
                            &mut idle_since,
                            session_id,
                            record,
                        )
                        .await
                        || !flush(
                            &endpoint.session,
                            path_id,
                            &mut path,
                            &mut *link,
                            service.now_ms(),
                            service.options.ack_delay_ms,
                            false,
                        )
                        .await
                    {
                        return None;
                    }
                }
                Some(())
            }
            .await;
            if started.is_none() {
                lock(&endpoint.session).detach(path_id);
                endpoint.notify.notify_waiters();
                return;
            }
            service
                .serve_path_bounded(endpoint, path_id, path, link)
                .await;
        });

        let Some((frames, commands_rx, engine)) = app_channels else {
            return Ok(AcceptOutcome::Resumed { session_id });
        };
        let loop_service = Arc::clone(self);
        let loop_endpoint = Arc::clone(&endpoint);
        tokio::spawn(async move {
            loop_service
                .run_commands(loop_endpoint, commands_rx, ticket)
                .await;
        });
        Ok(AcceptOutcome::New(SessionHandle {
            session_id,
            device,
            ticket,
            path: path_id,
            frames,
            commands: endpoint.commands.clone(),
            engine,
            closed: Arc::clone(&endpoint.closed),
            liveness: SessionLiveness {
                attached: endpoint.liveness.subscribe(),
                ever_live: Arc::clone(&endpoint.ever_live),
            },
            peer_inflates: lock(&endpoint.session).peer_inflates(),
        }))
    }

    /// Drains application frames into the logical session and wakes the path
    /// tasks that carry them.
    ///
    /// Exactly one of these runs per logical session. A resumed path attaches
    /// to the same session and never starts a second loop, so a direct-to-relay
    /// failover cannot reorder or duplicate the outbound stream.
    ///
    /// It also owns the session's end. It stops as soon as the session is
    /// closed (by the application, a revoke, a full retransmit window, or an
    /// eviction), and while no path is attached it wakes itself when the
    /// resume grace runs out, so an abandoned session is reclaimed even if no
    /// client ever connects again. Losing the last path also applies the
    /// per-device cap on detached sessions at once. On exit the session leaves
    /// the registry and drops its endpoint, which ends the application's
    /// frame stream once the path tasks are gone.
    async fn run_commands(
        &self,
        endpoint: Arc<SessionEndpoint>,
        mut commands: mpsc::UnboundedReceiver<SessionCommand>,
        mut ticket: ResumeTicket,
    ) {
        let mut attached = endpoint.liveness.subscribe();
        // Frames that did not fit the retransmit window. A busy session whose
        // device is away (a phone in the background) keeps queueing here for
        // the resume grace instead of being closed; they enter the window in
        // order as acknowledgements free it. Only past the cap does the
        // session end.
        let mut overflow = Overflow::default();
        // The one download frame waiting for room (`send_download`). It never
        // enters the overflow, so it cannot bring the session near its cap.
        let mut parked: Option<ParkedDownload> = None;
        let mut drain = tokio::time::interval(self.options.tick);
        drain.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        // The loop starts with the first path attached; a detach may already
        // have happened before it first runs, so transitions are seen here
        // rather than only through `changed`.
        let mut was_attached = true;
        loop {
            // Whatever woke the loop may have made room.
            if parked.is_some() && !endpoint.closed.load(Ordering::SeqCst) {
                let admitted = ParkedDownload::admit(
                    &mut parked,
                    &overflow,
                    &mut lock(&endpoint.session),
                    &ticket,
                    self.now_ms(),
                );
                if admitted {
                    endpoint.notify.notify_waiters();
                }
            }
            // Register for the wake-up before reading the flag, so a close
            // that lands in between is never missed.
            let notified = endpoint.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if endpoint.closed.load(Ordering::SeqCst) {
                break;
            }
            let detached = !*attached.borrow_and_update();
            if detached && was_attached {
                self.evict_detached();
                if endpoint.closed.load(Ordering::SeqCst) {
                    break;
                }
            }
            was_attached = !detached;
            let expiry = detached.then(|| {
                let guard = lock(&endpoint.session);
                let last_seen = guard.last_seen_ms;
                let grace = self.resume_grace_ms();
                // One millisecond past the grace, so the eviction that runs
                // then sees it as expired.
                self.started + Duration::from_millis(last_seen + grace + 1)
            });
            tokio::select! {
                command = commands.recv() => match command {
                    Some(SessionCommand::Reset(next)) => {
                        ticket = next;
                        overflow = Overflow::default();
                        if let Some(download) = parked.take() {
                            download.refuse(SecureError::Replaced);
                        }
                    }
                    // Tried at the top of the loop. The sender's turn lets
                    // only one call wait, so a frame still here belongs to a
                    // call that was dropped.
                    Some(SessionCommand::Download(download)) => parked = Some(download),
                    Some(SessionCommand::Frame(frame)) => {
                        let now = self.now_ms();
                        let mut session = lock(&endpoint.session);
                        if !session.token_matches(&ticket.token) {
                            continue;
                        }
                        let Some(frame) = for_peer(frame, &session) else {
                            continue;
                        };
                        if frame.payload.len() > DEFAULT_MAX_FRAME_BYTES {
                            endpoint.closed.store(true, Ordering::SeqCst);
                            endpoint.notify.notify_waiters();
                            continue;
                        }
                        overflow.drain(&mut session, now);
                        let accepted = if overflow.is_empty()
                            && session.has_room_for(frame.payload.len())
                        {
                            session.send(frame, now).is_ok()
                        } else {
                            overflow.push(
                                frame,
                                self.options.max_overflow_frames,
                                self.options.max_overflow_bytes,
                            )
                        };
                        drop(session);
                        if !accepted {
                            // The peer has not acknowledged a full window and
                            // a full overflow: stop pretending the session is
                            // healthy; the path tasks send `Close` and detach.
                            endpoint.closed.store(true, Ordering::SeqCst);
                        }
                        endpoint.notify.notify_waiters();
                    }
                    Some(SessionCommand::Close) | None => {
                        endpoint.closed.store(true, Ordering::SeqCst);
                        endpoint.notify.notify_waiters();
                    }
                },
                _ = &mut notified => {}
                _ = endpoint.room.notified(), if parked.is_some() => {}
                () = ParkedDownload::withdrawn(&mut parked) => parked = None,
                // A parked download is only checked again here, in case the
                // path task is held up between taking an acknowledgement and
                // signalling it. Without a path nothing is acknowledged.
                _ = drain.tick(), if !overflow.is_empty() || (parked.is_some() && !detached) => {
                    let before = overflow.len();
                    let mut session = lock(&endpoint.session);
                    if session.token_matches(&ticket.token) {
                        overflow.drain(&mut session, self.now_ms());
                    }
                    if overflow.len() != before {
                        endpoint.notify.notify_waiters();
                    }
                }
                changed = attached.changed() => {
                    if changed.is_err() {
                        break;
                    }
                }
                _ = tokio::time::sleep_until(expiry.unwrap_or_else(Instant::now)), if expiry.is_some() => {
                    self.evict_detached();
                }
            }
        }
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        sessions.retain(|_, other| !Arc::ptr_eq(other, &endpoint));
    }

    /// Reclaims expired detached sessions and applies the per-device cap.
    fn evict_detached(&self) {
        let now = self.now_ms();
        let mut sessions = self
            .sessions
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        self.evict_stale(&mut sessions, now);
    }

    /// Reads message 1 and authorizes the device without sending message 2 yet.
    /// A device the daemon does not know is answered with `NotPaired`, and the
    /// same socket may then restart once: a client always opens with plain `IK`
    /// and only falls back to `IKpsk2` after that reject.
    async fn handshake(
        &self,
        link: &mut dyn Link,
        session_id: SessionId,
        mut message: Vec<u8>,
    ) -> Result<(ServerPath, [u8; KEY_LEN], Option<[u8; TOKEN_LEN]>, Vec<u8>), SecureError> {
        let mut restarted = false;
        loop {
            match self.handshake_once(link, session_id, message).await {
                Err(SecureError::Rejected(RejectReason::NotPaired)) if !restarted => {
                    restarted = true;
                    let Ok(next) =
                        tokio::time::timeout(self.options.restart_timeout, link.recv_packet())
                            .await
                    else {
                        return Err(SecureError::Link(
                            "restart after NotPaired timed out".into(),
                        ));
                    };
                    let Some(next) = next.map_err(|error| SecureError::Link(error.to_string()))?
                    else {
                        return Err(SecureError::Rejected(RejectReason::NotPaired));
                    };
                    let packet = Packet::decode(&next)?;
                    if packet.kind != PacketKind::Handshake || packet.session_id != session_id {
                        return Err(SecureError::Rejected(RejectReason::NotPaired));
                    }
                    message = packet.body;
                }
                other => return other,
            }
        }
    }

    async fn handshake_once(
        &self,
        link: &mut dyn Link,
        session_id: SessionId,
        message: Vec<u8>,
    ) -> Result<(ServerPath, [u8; KEY_LEN], Option<[u8; TOKEN_LEN]>, Vec<u8>), SecureError> {
        // Read the live secret: a pairing payload installed after the daemon
        // started must be usable on the next handshake. The snapshot is only
        // a candidate; `consume_psk` decides who actually owns it.
        let psk_snapshot = self.psk();
        let policy = self.policy_snapshot();
        // The pattern is chosen per device, not per daemon: an allowlisted
        // device always speaks plain `IK`, and only a device with no allowlist
        // entry may use the one-time PSK (`IKpsk2`). Reading message 1 has no
        // external side effects, so while a secret is armed we try a no-PSK
        // responder first and replay the same message through a PSK responder
        // only when the plain one cannot use it. Nothing is consumed by the
        // attempt; only a completed new-device pairing burns the secret.
        let mut path = ServerPath::new(
            session_id,
            self.options.identity.clone(),
            None,
            self.options.rekey,
        );
        let mut first = path.read_handshake(&message, &policy);
        if let Some(psk) = psk_snapshot {
            let needs_psk = match &first {
                // The device key was authenticated but is not on the
                // allowlist, so the plain path rejected it rather than failed
                // to read it.
                Ok(ServerHandshakeRead::Rejected(RejectReason::NotPaired)) => true,
                // `IK` and `IKpsk2` initialise the handshake hash with
                // different protocol names, so an `IKpsk2` message 1 cannot be
                // read by a plain responder at all.
                Err(_) => true,
                _ => false,
            };
            if needs_psk {
                let mut psk_path = ServerPath::new(
                    session_id,
                    self.options.identity.clone(),
                    Some(psk),
                    self.options.rekey,
                );
                match psk_path.read_handshake(&message, &policy) {
                    Ok(step) => {
                        path = psk_path;
                        first = Ok(step);
                    }
                    Err(error) => {
                        // Neither pattern accepts this message. Keep the
                        // plain responder's clean allowlist rejection when it
                        // got that far; otherwise report the read failure.
                        if !matches!(
                            first,
                            Ok(ServerHandshakeRead::Rejected(RejectReason::NotPaired))
                        ) {
                            return Err(SecureError::Noise(error));
                        }
                    }
                }
            }
        }
        match first? {
            ServerHandshakeRead::Rejected(reason) => {
                let _ = reject(link, session_id, reason).await;
                Err(SecureError::Rejected(reason))
            }
            ServerHandshakeRead::Authorized {
                device,
                newly_paired,
                payload,
            } => {
                let snapshot = if newly_paired { psk_snapshot } else { None };
                if newly_paired && snapshot.is_none() {
                    let _ = reject(link, session_id, RejectReason::NotPaired).await;
                    return Err(SecureError::Rejected(RejectReason::NotPaired));
                }
                Ok((path, device, snapshot, payload))
            }
        }
    }

    async fn serve_path_bounded(
        &self,
        endpoint: Arc<SessionEndpoint>,
        path_id: PathId,
        mut path: ServerPath,
        mut link: Box<dyn Link>,
    ) {
        let mut idle_since = self.now_ms();
        let mut last_wake = 0u64;
        let session_id = session_id_of(&endpoint.session);
        let tick_ms = self.options.tick.as_millis() as u64;
        // A relay ping can sit behind the other machines' downloads. Leave
        // time for the client's 25 s watchdog plus its idle interval.
        let timeout = if link.is_relay() {
            self.options.path_timeout.max(Duration::from_secs(35))
        } else {
            self.options.path_timeout
        };
        let path_timeout_ms = timeout.as_millis() as u64;

        loop {
            // Register for the wake-up before reading any state, so a frame
            // queued or a close signalled in between is never missed: the
            // path sleeps until its next deadline, not on a fixed tick.
            let notified = endpoint.notify.notified();
            tokio::pin!(notified);
            notified.as_mut().enable();
            if endpoint.closed.load(Ordering::SeqCst)
                || self.paths_held.load(Ordering::SeqCst)
                || !lock(&endpoint.session).attached.contains(&path_id)
            {
                break;
            }
            // The next retransmit or coalesced ack (only on the active outbound
            // path), or the idle cut, never closer together than `tick` so a
            // due record cannot spin.
            let wake = {
                let idle_cut = idle_since.saturating_add(path_timeout_ms).saturating_add(1);
                let guard = lock(&endpoint.session);
                let due = if guard.active_path == Some(path_id) {
                    guard
                        .next_deadline(self.options.ack_delay_ms)
                        .map_or(idle_cut, |due| due.min(idle_cut))
                } else {
                    idle_cut
                };
                drop(guard);
                let floor = last_wake.saturating_add(tick_ms);
                self.started + Duration::from_millis(due.max(floor))
            };
            let keep_going = tokio::select! {
                // The session command loop queued a frame, or the session was
                // closed/revoked. Either way, wake up and flush promptly.
                _ = &mut notified => true,
                packet = link.recv_packet() => {
                    let keep_going = self.on_packet(
                        &endpoint.session,
                        path_id,
                        &mut path,
                        &mut *link,
                        &endpoint.frames,
                        &mut idle_since,
                        packet,
                    )
                    .await;
                    // Any record can carry an acknowledgement.
                    endpoint.room.notify_one();
                    keep_going
                }
                _ = tokio::time::sleep_until(wake) => {
                    let now = self.now_ms();
                    last_wake = now;
                    self.timer_wakes.fetch_add(1, Ordering::Relaxed);
                    now.saturating_sub(idle_since) <= path_timeout_ms
                }
            };

            if !keep_going {
                break;
            }
            if !flush(
                &endpoint.session,
                path_id,
                &mut path,
                &mut *link,
                self.now_ms(),
                self.options.ack_delay_ms,
                false,
            )
            .await
            {
                break;
            }
        }

        if endpoint.closed.load(Ordering::SeqCst) {
            // Tell the peer this path is finished so it drops the socket now
            // rather than waiting for the timeout. Every attached path sends a
            // Close; the peer treats the first one as final.
            let (ack, ack_bits) = lock(&endpoint.session).ack_state();
            let mut record = Record::control(&Control::Close { code: 0 });
            record.ack = ack;
            record.ack_bits = ack_bits;
            let _ = send_record(&mut path, &mut *link, session_id, record).await;
        }

        lock(&endpoint.session).detach(path_id);
        endpoint.notify.notify_waiters();
    }

    #[allow(clippy::too_many_arguments)]
    async fn on_packet(
        &self,
        session: &Arc<Mutex<ServerSession>>,
        path_id: PathId,
        path: &mut ServerPath,
        link: &mut dyn Link,
        frames: &mpsc::Sender<AppFrame>,
        idle_since: &mut u64,
        packet: Result<Option<Vec<u8>>, LinkError>,
    ) -> bool {
        let bytes = match packet {
            Ok(Some(bytes)) => bytes,
            Ok(None) | Err(_) => return false,
        };
        let Ok(packet) = Packet::decode(&bytes) else {
            return false;
        };
        match packet.kind {
            PacketKind::Record => {
                let Ok(plaintext) = path.open(&packet.body) else {
                    return false;
                };
                let Ok(record) = Record::decode_plaintext(&plaintext) else {
                    return false;
                };
                self.handle_record(
                    session,
                    path_id,
                    path,
                    link,
                    frames,
                    idle_since,
                    packet.session_id,
                    record,
                )
                .await
            }
            // A second handshake on a live path is ignored; the peer opens a
            // new socket for a new path instead.
            PacketKind::Handshake => true,
            PacketKind::Reject => false,
        }
    }

    #[allow(clippy::too_many_arguments)]
    async fn handle_record(
        &self,
        session: &Arc<Mutex<ServerSession>>,
        path_id: PathId,
        path: &mut ServerPath,
        link: &mut dyn Link,
        frames: &mpsc::Sender<AppFrame>,
        idle_since: &mut u64,
        session_id: SessionId,
        record: Record,
    ) -> bool {
        // A path proves it is alive by authenticating anything, and a
        // health probe is a control record. An idle session sends no
        // data but keeps pinging; if only data reset this deadline, the
        // daemon would close a perfectly live path after
        // `path_timeout` of quiet.
        //
        // The same probe also resets the session's resume grace. A
        // device that has been idle for longer than that grace is
        // still alive, so detaching its path must leave it resumable
        // instead of evicting it before its token is even looked up.
        let now = self.now_ms();
        *idle_since = now;
        if record.kind == RecordKind::Control {
            let mut guard = lock(session);
            // If a fresh engine restart detached this older path, refuse every
            // further record so nothing from the old path can be mistaken for
            // the new engine's frames (ADR-178).
            if !guard.attached.contains(&path_id) {
                return false;
            }
            guard.mark_seen(now);
        }
        match record.kind {
            RecordKind::Data | RecordKind::Ack => {
                let deliveries = {
                    let mut guard = lock(session);
                    let incoming = Incoming {
                        kind: if record.kind == RecordKind::Ack {
                            IncomingKind::Ack
                        } else {
                            IncomingKind::Data
                        },
                        binary: record.binary,
                        compressed: record.compressed,
                        msg_id: record.msg_id,
                        frag_index: record.frag_index,
                        frag_last: record.frag_last,
                        seq: record.seq,
                        ack: record.ack,
                        ack_bits: record.ack_bits,
                        payload: record.payload,
                    };
                    match guard.on_record(path_id, incoming, now) {
                        Ok(deliveries) => deliveries,
                        Err(_) => return false,
                    }
                };
                for frame in deliveries {
                    let Ok(slot) = frames.reserve().await else {
                        return false;
                    };
                    // A full application channel may have delayed delivery
                    // across a takeover. Commit under the attachment lock.
                    let mut guard = lock(session);
                    if !guard.attached.contains(&path_id) {
                        return false;
                    }
                    guard.delivered_frames += 1;
                    slot.send(frame);
                }
                true
            }
            RecordKind::Control => match Control::decode(&record.payload) {
                Ok(Control::Ping { nonce, sent_ms }) => {
                    let (ack, ack_bits) = lock(session).ack_state();
                    let mut reply = Record::control(&Control::Pong { nonce, sent_ms });
                    reply.ack = ack;
                    reply.ack_bits = ack_bits;
                    send_record(path, link, session_id, reply).await.is_ok()
                }
                Ok(Control::Pong { nonce, sent_ms }) => {
                    lock(session).on_pong(
                        path_id,
                        record.ack,
                        record.ack_bits,
                        (nonce, sent_ms),
                        now,
                    );
                    true
                }
                Ok(Control::Close { .. })
                | Ok(Control::Open { .. })
                | Ok(Control::Welcome { .. })
                | Err(_) => false,
            },
        }
    }

    fn evict_stale(&self, sessions: &mut HashMap<SessionId, Arc<SessionEndpoint>>, now: u64) {
        // Keep a detached session long enough for a client to resume it, then
        // reclaim it. The application protocol replays its own gap if the
        // resume arrives too late.
        sessions.retain(|_, endpoint| {
            let keep = if endpoint.closed.load(Ordering::SeqCst) {
                false
            } else {
                let guard = lock(&endpoint.session);
                let grace = self.resume_grace_ms();
                !guard.attached.is_empty()
                    || (!guard.superseded && now.saturating_sub(guard.last_seen_ms) < grace)
            };
            if !keep {
                // Ends the application loop of a session nobody can resume.
                endpoint.closed.store(true, Ordering::SeqCst);
                endpoint.notify.notify_waiters();
            }
            keep
        });
        // Only proven sessions enter the registry. Keep the newest ones.
        let cap = self.options.max_detached_per_device.max(1);
        let mut detached: HashMap<[u8; KEY_LEN], Vec<(u64, SessionId)>> = HashMap::new();
        for (id, endpoint) in sessions.iter() {
            let guard = lock(&endpoint.session);
            if let Some(device) = guard.device
                && guard.attached.is_empty()
            {
                detached
                    .entry(device)
                    .or_default()
                    .push((guard.last_seen_ms, *id));
            }
        }
        for (_, mut list) in detached {
            if list.len() <= cap {
                continue;
            }
            list.sort_by_key(|entry| std::cmp::Reverse(entry.0));
            for (_, id) in list.into_iter().skip(cap) {
                if let Some(endpoint) = sessions.remove(&id) {
                    endpoint.closed.store(true, Ordering::SeqCst);
                    endpoint.notify.notify_waiters();
                }
            }
        }
    }

    /// The effective resume grace in milliseconds. Never shorter than four
    /// path timeouts, the window a failover needs.
    fn resume_grace_ms(&self) -> u64 {
        let grace = self.options.resume_grace.as_millis() as u64;
        grace.max(self.options.path_timeout.as_millis() as u64 * 4)
    }

    fn now_ms(&self) -> u64 {
        self.started.elapsed().as_millis() as u64
    }
}

/// Secure connection failures.
#[derive(Debug, thiserror::Error)]
pub enum SecureError {
    /// Framing failure.
    #[error(transparent)]
    Wire(#[from] WireError),
    /// Noise failure.
    #[error(transparent)]
    Noise(#[from] NoiseError),
    /// Session-layer failure.
    #[error(transparent)]
    Session(#[from] SessionError),
    /// The link failed.
    #[error("{0}")]
    Link(String),
    /// The peer rejected the path.
    #[error("the peer rejected the path: {0:?}")]
    Rejected(RejectReason),
    /// The resume token was absent, unknown or wrong.
    #[error("the device is not paired")]
    NotPaired,
    /// The peer closed before the session was established.
    #[error("the connection closed before the session was established")]
    Closed,
    /// A new client engine took the session over, and output meant for the
    /// previous one was discarded. The session goes on.
    #[error("a new client engine took the session over")]
    Replaced,
    /// The peer violated the protocol.
    #[error("secure transport protocol violation: {0}")]
    Protocol(&'static str),
}

async fn send_handshake(
    link: &mut dyn Link,
    session_id: SessionId,
    body: Vec<u8>,
) -> Result<(), SecureError> {
    link.send_packet(
        Packet {
            kind: PacketKind::Handshake,
            session_id,
            body,
        }
        .encode(),
    )
    .await
    .map_err(|error| SecureError::Link(error.to_string()))
}

/// `frame` as the attached client can read it: a frame compressed while an
/// engine that inflates was attached is inflated again once one that does
/// not has taken over (ADR-211). Compression is decided when the
/// application queues a frame, and the client can change before the frame
/// enters the window, so it is checked again here, under the session lock
/// the attach also takes. `None` only for a frame that does not inflate,
/// which this daemon never compresses.
fn for_peer(frame: AppFrame, session: &ServerSession) -> Option<AppFrame> {
    if !frame.compressed || session.inflates() {
        return Some(frame);
    }
    let payload = crate::compress::inflate(&frame.payload)?;
    Some(AppFrame {
        binary: frame.binary,
        compressed: false,
        payload,
    })
}

/// Frames queued beyond a full retransmit window, bounded by count and bytes.
#[derive(Default)]
struct Overflow {
    frames: VecDeque<AppFrame>,
    bytes: usize,
}

impl Overflow {
    fn is_empty(&self) -> bool {
        self.frames.is_empty()
    }

    fn len(&self) -> usize {
        self.frames.len()
    }

    /// Queues `frame`; `false` when the cap is reached.
    fn push(&mut self, frame: AppFrame, max_frames: usize, max_bytes: usize) -> bool {
        if self.frames.len() >= max_frames || self.bytes + frame.payload.len() > max_bytes {
            return false;
        }
        self.bytes += frame.payload.len();
        self.frames.push_back(frame);
        true
    }

    /// Moves queued frames into the session window, in order, while they fit.
    fn drain(&mut self, session: &mut ServerSession, now: u64) {
        while let Some(front) = self.frames.front_mut() {
            if front.compressed && !session.inflates() {
                // Compressed for an engine that has since been replaced by
                // one that does not inflate (ADR-211).
                let Some(plain) = for_peer(front.clone(), session) else {
                    self.bytes -= front.payload.len();
                    self.frames.pop_front();
                    continue;
                };
                self.bytes = self.bytes - front.payload.len() + plain.payload.len();
                *front = plain;
            }
            if !session.has_room_for(front.payload.len()) {
                return;
            }
            let Some(frame) = self.frames.pop_front() else {
                return;
            };
            self.bytes -= frame.payload.len();
            // A frame too large for any window is dropped rather than
            // blocking everything behind it; the application never sends one.
            let _ = session.send(frame, now);
        }
    }
}

/// A download frame that waits in the command loop for room in the window,
/// and the [`SessionSender::send_download`] call waiting with it.
struct ParkedDownload {
    frame: AppFrame,
    admitted: oneshot::Sender<Result<(), SecureError>>,
    engine: watch::Receiver<u64>,
}

impl ParkedDownload {
    /// Moves the parked frame into the session window if it may enter now;
    /// `true` when it did. The slot is emptied unless the frame has to wait
    /// longer: behind frames in the overflow, or for room.
    fn admit(
        parked: &mut Option<Self>,
        overflow: &Overflow,
        session: &mut ServerSession,
        ticket: &ResumeTicket,
        now: u64,
    ) -> bool {
        let Some(download) = parked.take() else {
            return false;
        };
        if download.admitted.is_closed() {
            return false;
        }
        // The ticket catches a pending Reset. The reader's binding also
        // catches a Reset processed between checking and queueing the frame.
        if !session.token_matches(&ticket.token) || download.engine.has_changed().unwrap_or(true) {
            download.refuse(SecureError::Replaced);
            return false;
        }
        if !overflow.is_empty() || !session.has_room_for_download(download.frame.payload.len()) {
            *parked = Some(download);
            return false;
        }
        let outcome = session.send(download.frame, now).map_err(SecureError::from);
        let admitted = outcome.is_ok();
        let _ = download.admitted.send(outcome);
        admitted
    }

    /// Discards the frame and tells the waiting call why.
    fn refuse(self, error: SecureError) {
        let _ = self.admitted.send(Err(error));
    }

    /// Resolves when the call waiting with the parked frame is dropped; never
    /// while nothing is parked. Cancel-safe.
    async fn withdrawn(parked: &mut Option<Self>) {
        match parked {
            Some(download) => download.admitted.closed().await,
            None => std::future::pending().await,
        }
    }
}

/// Bounds every write on a path, so a half-open socket whose send never
/// completes cannot hold the path task (and with it the session's endpoint)
/// past twice the path timeout.
struct BoundedWrites {
    inner: Box<dyn Link>,
    timeout: Duration,
}

#[async_trait]
impl Link for BoundedWrites {
    fn is_relay(&self) -> bool {
        self.inner.is_relay()
    }

    async fn send_packet(&mut self, packet: Vec<u8>) -> Result<(), LinkError> {
        match tokio::time::timeout(self.timeout, self.inner.send_packet(packet)).await {
            Ok(result) => result,
            Err(_) => Err(LinkError::Transport("write timed out".into())),
        }
    }

    async fn recv_packet(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
        self.inner.recv_packet().await
    }
}

async fn reject(
    link: &mut dyn Link,
    session_id: SessionId,
    reason: RejectReason,
) -> Result<(), SecureError> {
    link.send_packet(
        Packet {
            kind: PacketKind::Reject,
            session_id,
            body: vec![reason as u8],
        }
        .encode(),
    )
    .await
    .map_err(|error| SecureError::Link(error.to_string()))
}

async fn send_record(
    path: &mut ServerPath,
    link: &mut dyn Link,
    session_id: SessionId,
    record: Record,
) -> Result<(), SecureError> {
    let plaintext = record.encode_plaintext()?;
    let ciphertext = path.seal(&plaintext)?;
    link.send_packet(
        Packet {
            kind: PacketKind::Record,
            session_id,
            body: ciphertext,
        }
        .encode(),
    )
    .await
    .map_err(|error| SecureError::Link(error.to_string()))
}

async fn send_batch(
    path: &mut ServerPath,
    link: &mut dyn Link,
    session_id: SessionId,
    (outgoing, probe): (Vec<Outgoing>, Option<Control>),
    ack: u64,
    ack_bits: u32,
) -> Result<(), SecureError> {
    for record in outgoing {
        send_outgoing(path, link, session_id, record, ack, ack_bits).await?;
    }
    if let Some(probe) = probe {
        let mut record = Record::control(&probe);
        record.ack = ack;
        record.ack_bits = ack_bits;
        send_record(path, link, session_id, record).await?;
    }
    Ok(())
}

async fn send_outgoing(
    path: &mut ServerPath,
    link: &mut dyn Link,
    session_id: SessionId,
    outgoing: Outgoing,
    ack: u64,
    ack_bits: u32,
) -> Result<(), SecureError> {
    let record = Record {
        kind: RecordKind::Data,
        binary: outgoing.binary,
        compressed: outgoing.compressed,
        inflates: false,
        msg_id: outgoing.msg_id,
        frag_index: outgoing.frag_index,
        frag_last: outgoing.frag_last,
        seq: outgoing.seq,
        ack,
        ack_bits,
        payload: outgoing.payload.to_vec(),
    };
    send_record(path, link, session_id, record).await
}

async fn flush(
    session: &Arc<Mutex<ServerSession>>,
    path_id: PathId,
    path: &mut ServerPath,
    link: &mut dyn Link,
    now: u64,
    ack_delay_ms: u64,
    all: bool,
) -> bool {
    let (outgoing, ack, ack_bits, bare_ack) = {
        let mut guard = lock(session);
        if !guard.attached.contains(&path_id) {
            return false;
        }
        // Only the session's active outbound path drains the send window so an
        // idle standby or dying half-open socket cannot steal responses from
        // the path the client is actually using (ADR-009, ADR-178).
        if guard.active_path != Some(path_id) {
            return true;
        }
        let (ack, ack_bits) = guard.ack_state();
        let outgoing = guard.send_batch(now, all);
        let bare_ack = guard.take_ack(now, ack_delay_ms);
        (outgoing, ack, ack_bits, bare_ack)
    };
    let session_id = session_id_of(session);
    if send_batch(path, link, session_id, outgoing, ack, ack_bits)
        .await
        .is_err()
    {
        return false;
    }
    if let Some((ack, ack_bits)) = bare_ack {
        let record = Record::ack(ack, ack_bits);
        if send_record(path, link, session_id, record).await.is_err() {
            return false;
        }
    }
    true
}

fn session_id_of(session: &Arc<Mutex<ServerSession>>) -> SessionId {
    lock(session).session_id
}

fn lock(session: &Arc<Mutex<ServerSession>>) -> std::sync::MutexGuard<'_, ServerSession> {
    session
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::KEY_LEN;
    use crate::noise::{Handshake, HandshakeConfig, RekeyLimits, SecureChannel};
    use crate::wire::SESSION_ID_LEN;

    #[test]
    fn a_failed_consumed_hook_refuses_the_pairing_and_keeps_the_secret_closed() {
        // A pairing that cannot delete its durable one-time secret must not be
        // reported as paired: otherwise a restart re-arms the same QR.
        let service = SecureService::new(
            SecureOptions::new(DeviceIdentity::generate().unwrap()).with_psk([9u8; TOKEN_LEN]),
        );
        service.set_psk_consumed_hook(Arc::new(|_| Err("disk full".into())));
        assert!(!service.paired_through_psk(Some([9u8; TOKEN_LEN]), [4u8; KEY_LEN]));
        assert!(!service.is_allowed(&[4u8; KEY_LEN]));
        assert_eq!(service.psk(), None, "the secret must stay consumed");
        assert!(
            !service.consume_psk(&[9u8; TOKEN_LEN]),
            "a consumed secret cannot be retried"
        );
    }

    #[test]
    fn a_successful_consumed_hook_allows_the_pairing() {
        let service = SecureService::new(
            SecureOptions::new(DeviceIdentity::generate().unwrap()).with_psk([9u8; TOKEN_LEN]),
        );
        service.set_psk_consumed_hook(Arc::new(|_| Ok(())));
        assert!(service.paired_through_psk(Some([9u8; TOKEN_LEN]), [4u8; KEY_LEN]));
        assert!(service.is_allowed(&[4u8; KEY_LEN]));
    }

    #[test]
    fn default_policy_rejects_unknown_devices() {
        let service = SecureService::new(SecureOptions::new(DeviceIdentity::generate().unwrap()));
        assert!(!service.is_allowed(&[1u8; KEY_LEN]));
        service.allow([1u8; KEY_LEN]);
        assert!(service.is_allowed(&[1u8; KEY_LEN]));
        service.revoke([1u8; KEY_LEN]);
        assert!(!service.is_allowed(&[1u8; KEY_LEN]));
    }

    #[test]
    fn the_pairing_secret_is_consumed_exactly_once() {
        let service = SecureService::new(
            SecureOptions::new(DeviceIdentity::generate().unwrap()).with_psk([9u8; TOKEN_LEN]),
        );
        // Two handshakes both took a snapshot of the live secret.
        assert!(service.consume_psk(&[9u8; TOKEN_LEN]));
        assert!(!service.consume_psk(&[9u8; TOKEN_LEN]));
        assert_eq!(service.psk(), None);
    }

    #[test]
    fn a_wrong_secret_does_not_consume_the_live_one() {
        let service = SecureService::new(
            SecureOptions::new(DeviceIdentity::generate().unwrap()).with_psk([9u8; TOKEN_LEN]),
        );
        assert!(!service.consume_psk(&[1u8; TOKEN_LEN]));
        assert_eq!(service.psk(), Some([9u8; TOKEN_LEN]));
    }

    #[test]
    fn psk_options_enable_pairing() {
        let service = SecureService::new(
            SecureOptions::new(DeviceIdentity::generate().unwrap()).with_psk([9u8; TOKEN_LEN]),
        );
        assert_eq!(service.options().psk, Some([9u8; TOKEN_LEN]));
        assert!(
            service
                .options()
                .policy
                .authorize(&[1u8; KEY_LEN], true)
                .is_ok()
        );
    }

    #[test]
    fn ticket_is_stable_for_a_session() {
        let session = ServerSession::new([3u8; SESSION_ID_LEN], 0).unwrap();
        let ticket = ResumeTicket {
            session_id: session.session_id,
            token: session.token,
        };
        assert_eq!(
            ResumeTicket::decode(&ticket.encode()).unwrap().token,
            ticket.token
        );
    }

    #[test]
    fn handshake_starts_with_the_pinned_daemon_key() {
        let daemon = DeviceIdentity::generate().unwrap();
        let client = DeviceIdentity::generate().unwrap();
        let session = [4u8; SESSION_ID_LEN];
        let (_handshake, message) = Handshake::start_initiator(&HandshakeConfig {
            session_id: &session,
            local_static: client.noise_secret(),
            remote_static: Some(&daemon.public().noise_public),
            psk: None,
        })
        .unwrap();
        assert!(!message.is_empty());
    }

    // ---- round 6: possession of the PSK is proven by the first record ----

    struct MemLink {
        relay: bool,
        tx: tokio::sync::mpsc::UnboundedSender<Vec<u8>>,
        rx: tokio::sync::mpsc::UnboundedReceiver<Vec<u8>>,
    }

    #[async_trait]
    impl Link for MemLink {
        fn is_relay(&self) -> bool {
            self.relay
        }

        async fn send_packet(&mut self, packet: Vec<u8>) -> Result<(), LinkError> {
            self.tx.send(packet).map_err(|_| LinkError::Closed)
        }
        async fn recv_packet(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
            Ok(self.rx.recv().await)
        }
    }

    fn mem_pair() -> (MemLink, MemLink) {
        let (a_tx, b_rx) = tokio::sync::mpsc::unbounded_channel();
        let (b_tx, a_rx) = tokio::sync::mpsc::unbounded_channel();
        (
            MemLink {
                relay: false,
                tx: a_tx,
                rx: a_rx,
            },
            MemLink {
                relay: false,
                tx: b_tx,
                rx: b_rx,
            },
        )
    }

    fn hs_packet(session: SessionId, body: Vec<u8>) -> Vec<u8> {
        Packet {
            kind: PacketKind::Handshake,
            session_id: session,
            body,
        }
        .encode()
    }

    fn open_record(channel: &mut SecureChannel, session: SessionId) -> Vec<u8> {
        let record = Record::control(&Control::Open {
            token: None,
            recv_next: 0,
            send_next: 0,
            mode: OpenMode::Legacy,
        });
        Packet {
            kind: PacketKind::Record,
            session_id: session,
            body: channel.seal(&record.encode_plaintext().unwrap()).unwrap(),
        }
        .encode()
    }

    fn reject_reason(packet: &[u8]) -> Option<RejectReason> {
        let packet = Packet::decode(packet).ok()?;
        (packet.kind == PacketKind::Reject)
            .then(|| packet.body.first().copied().and_then(RejectReason::from_u8))
            .flatten()
    }

    fn armed_service(psk: [u8; TOKEN_LEN]) -> Arc<SecureService> {
        let service = Arc::new(SecureService::new(SecureOptions::new(
            DeviceIdentity::generate().unwrap(),
        )));
        service.set_psk(psk);
        service
    }

    #[tokio::test]
    async fn an_ikpsk2_message_one_with_a_wrong_secret_burns_nothing() {
        let secret = [0x7eu8; TOKEN_LEN];
        let service = armed_service(secret);
        let attacker = DeviceIdentity::generate().unwrap();
        let session = [5u8; SESSION_ID_LEN];
        let (mut client, server) = mem_pair();
        let task = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server)).await.map(|_| ()) }
        });
        let wrong = [0x11u8; TOKEN_LEN];
        let (_handshake, message) = Handshake::start_initiator(&HandshakeConfig {
            session_id: &session,
            local_static: attacker.noise_secret(),
            remote_static: Some(&service.public_identity().noise_public),
            psk: Some(&wrong),
        })
        .unwrap();
        client
            .send_packet(hs_packet(session, message))
            .await
            .unwrap();
        // The attacker cannot derive the transport keys, so all it can send is
        // a forged first record.
        let _msg2 = client.recv_packet().await.unwrap();
        let forged = Packet {
            kind: PacketKind::Record,
            session_id: session,
            body: vec![0xAB; 64],
        }
        .encode();
        client.send_packet(forged).await.unwrap();
        let outcome = task.await.unwrap();
        assert!(outcome.is_err(), "a forged first record must be refused");
        assert!(!service.is_allowed(&attacker.public().noise_public));
        assert_eq!(service.psk(), Some(secret), "the secret must stay armed");
    }

    #[tokio::test]
    async fn a_correct_secret_pairs_only_after_the_first_record() {
        let secret = [0x7fu8; TOKEN_LEN];
        let service = armed_service(secret);
        let device = DeviceIdentity::generate().unwrap();
        let key = device.public().noise_public;
        let session = [6u8; SESSION_ID_LEN];
        let (mut client, server) = mem_pair();
        let task = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server)).await.map(|_| ()) }
        });
        let (mut handshake, message) = Handshake::start_initiator(&HandshakeConfig {
            session_id: &session,
            local_static: device.noise_secret(),
            remote_static: Some(&service.public_identity().noise_public),
            psk: Some(&secret),
        })
        .unwrap();
        client
            .send_packet(hs_packet(session, message))
            .await
            .unwrap();
        let reply = Packet::decode(&client.recv_packet().await.unwrap().unwrap()).unwrap();
        handshake.read(&reply.body).unwrap();
        assert!(
            !service.is_allowed(&key) && service.psk() == Some(secret),
            "nothing may be consumed or allowed before the first record"
        );
        let mut channel = handshake.into_channel(RekeyLimits::default()).unwrap();
        client
            .send_packet(open_record(&mut channel, session))
            .await
            .unwrap();
        // The Welcome arrives only after the pairing is committed.
        let welcome = client.recv_packet().await.unwrap().unwrap();
        assert_eq!(Packet::decode(&welcome).unwrap().kind, PacketKind::Record);
        assert!(service.is_allowed(&key));
        assert_eq!(service.psk(), None);
        assert!(matches!(task.await.unwrap(), Ok(())));
    }

    /// Dials `service` as `device` with `secret` over a link from `origin`
    /// and says whether the first record was welcomed.
    async fn psk_pairs_from(
        service: &Arc<SecureService>,
        device: &DeviceIdentity,
        secret: [u8; TOKEN_LEN],
        origin: LinkOrigin,
        tag: u8,
    ) -> bool {
        let session = [tag; SESSION_ID_LEN];
        let (mut client, server) = mem_pair();
        let task = tokio::spawn({
            let service = Arc::clone(service);
            async move {
                service
                    .accept_from(Box::new(server), origin)
                    .await
                    .map(|_| ())
            }
        });
        let mut channel =
            client_handshake(&mut client, service, device, session, Some(&secret)).await;
        client
            .send_packet(open_record(&mut channel, session))
            .await
            .unwrap();
        let answer = client.recv_packet().await.unwrap().unwrap();
        let welcomed = Packet::decode(&answer).unwrap().kind == PacketKind::Record;
        let outcome = task.await.unwrap();
        assert_eq!(welcomed, outcome.is_ok());
        welcomed
    }

    #[tokio::test]
    async fn a_loopback_only_secret_pairs_only_over_loopback() {
        // An SSH pairing (ADR-142): a LAN listener that is on must not
        // accept the full-scope secret meant for the SSH forward.
        let secret = [0x5cu8; TOKEN_LEN];
        let service = Arc::new(SecureService::new(SecureOptions::new(
            DeviceIdentity::generate().unwrap(),
        )));
        service.set_loopback_psk(secret);
        assert!(service.psk_is_loopback_only());

        let network = DeviceIdentity::generate().unwrap();
        assert!(!psk_pairs_from(&service, &network, secret, LinkOrigin::Remote, 31).await);
        assert!(!service.is_allowed(&network.public().noise_public));
        assert_eq!(service.psk(), Some(secret), "the secret stays armed");

        let forwarded = DeviceIdentity::generate().unwrap();
        assert!(psk_pairs_from(&service, &forwarded, secret, LinkOrigin::Loopback, 32).await);
        assert!(service.is_allowed(&forwarded.public().noise_public));
        assert_eq!(service.psk(), None);

        // An ordinary secret pairs from anywhere, as before.
        let other = [0x5du8; TOKEN_LEN];
        service.set_psk(other);
        assert!(!service.psk_is_loopback_only());
        let lan = DeviceIdentity::generate().unwrap();
        assert!(psk_pairs_from(&service, &lan, other, LinkOrigin::Remote, 33).await);
    }

    #[tokio::test]
    async fn a_revoke_during_the_handshake_is_not_missed() {
        let service = Arc::new(SecureService::new(SecureOptions::new(
            DeviceIdentity::generate().unwrap(),
        )));
        let device = DeviceIdentity::generate().unwrap();
        let key = device.public().noise_public;
        service.allow(key);
        let session = [7u8; SESSION_ID_LEN];
        let (mut client, server) = mem_pair();
        let task = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server)).await.map(|_| ()) }
        });
        let (mut handshake, message) = Handshake::start_initiator(&HandshakeConfig {
            session_id: &session,
            local_static: device.noise_secret(),
            remote_static: Some(&service.public_identity().noise_public),
            psk: None,
        })
        .unwrap();
        client
            .send_packet(hs_packet(session, message))
            .await
            .unwrap();
        let reply = Packet::decode(&client.recv_packet().await.unwrap().unwrap()).unwrap();
        handshake.read(&reply.body).unwrap();
        service.revoke(key);
        let mut channel = handshake.into_channel(RekeyLimits::default()).unwrap();
        client
            .send_packet(open_record(&mut channel, session))
            .await
            .unwrap();
        let answer = client.recv_packet().await.unwrap().unwrap();
        assert_eq!(reject_reason(&answer), Some(RejectReason::Revoked));
        assert!(task.await.unwrap().is_err());
        assert_eq!(service.session_count(), 0);
    }

    // ---- round 6 follow-up: deadlines, ordering, uniform rejects ----

    fn forged_record(session: SessionId) -> Vec<u8> {
        Packet {
            kind: PacketKind::Record,
            session_id: session,
            body: vec![0xAB; 64],
        }
        .encode()
    }

    fn open_with_token(
        channel: &mut SecureChannel,
        session: SessionId,
        token: Option<[u8; TOKEN_LEN]>,
    ) -> Vec<u8> {
        let record = Record::control(&Control::Open {
            token,
            recv_next: 0,
            send_next: 0,
            mode: OpenMode::Legacy,
        });
        Packet {
            kind: PacketKind::Record,
            session_id: session,
            body: channel.seal(&record.encode_plaintext().unwrap()).unwrap(),
        }
        .encode()
    }

    /// Opens a handshake as `device` and returns the completed channel.
    async fn client_handshake(
        client: &mut MemLink,
        service: &SecureService,
        device: &DeviceIdentity,
        session: SessionId,
        psk: Option<&[u8; TOKEN_LEN]>,
    ) -> SecureChannel {
        let (mut handshake, message) = Handshake::start_initiator(&HandshakeConfig {
            session_id: &session,
            local_static: device.noise_secret(),
            remote_static: Some(&service.public_identity().noise_public),
            psk,
        })
        .unwrap();
        client
            .send_packet(hs_packet(session, message))
            .await
            .unwrap();
        let reply = Packet::decode(&client.recv_packet().await.unwrap().unwrap()).unwrap();
        handshake.read(&reply.body).unwrap();
        handshake.into_channel(RekeyLimits::default()).unwrap()
    }

    #[tokio::test(start_paused = true)]
    async fn an_unknown_key_cannot_hold_the_task_open() {
        let secret = [0x21u8; TOKEN_LEN];
        let service = armed_service(secret);
        let stranger = DeviceIdentity::generate().unwrap();
        let session = [8u8; SESSION_ID_LEN];
        let (mut client, server) = mem_pair();
        let task = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server)).await.map(|_| ()) }
        });
        // Plain IK from an unknown key is answered with NotPaired; the client
        // then goes silent but keeps the socket open.
        let (_handshake, message) = Handshake::start_initiator(&HandshakeConfig {
            session_id: &session,
            local_static: stranger.noise_secret(),
            remote_static: Some(&service.public_identity().noise_public),
            psk: None,
        })
        .unwrap();
        client
            .send_packet(hs_packet(session, message))
            .await
            .unwrap();
        let answer = client.recv_packet().await.unwrap().unwrap();
        assert_eq!(reject_reason(&answer), Some(RejectReason::NotPaired));
        let finished = tokio::time::timeout(Duration::from_secs(11), task).await;
        assert!(
            finished.is_ok(),
            "the server task must end within the handshake deadline"
        );
        assert!(finished.unwrap().unwrap().is_err());
        drop(client);
    }

    #[tokio::test(start_paused = true)]
    async fn a_silent_peer_after_the_handshake_is_dropped_too() {
        let service = armed_service([0x22u8; TOKEN_LEN]);
        let device = DeviceIdentity::generate().unwrap();
        service.allow(device.public().noise_public);
        let session = [9u8; SESSION_ID_LEN];
        let (mut client, server) = mem_pair();
        let task = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server)).await.map(|_| ()) }
        });
        let _channel = client_handshake(&mut client, &service, &device, session, None).await;
        // The Open record never comes.
        let finished = tokio::time::timeout(Duration::from_secs(11), task).await;
        assert!(finished.is_ok(), "a silent peer must hit the deadline");
        drop(client);
    }

    #[tokio::test]
    async fn a_psk_with_a_bogus_token_is_refused_before_pairing() {
        let secret = [0x23u8; TOKEN_LEN];
        let service = armed_service(secret);
        let device = DeviceIdentity::generate().unwrap();
        let key = device.public().noise_public;
        let session = [10u8; SESSION_ID_LEN];
        let (mut client, server) = mem_pair();
        let task = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server)).await.map(|_| ()) }
        });
        let mut channel =
            client_handshake(&mut client, &service, &device, session, Some(&secret)).await;
        client
            .send_packet(open_with_token(
                &mut channel,
                session,
                Some([0x99; TOKEN_LEN]),
            ))
            .await
            .unwrap();
        let answer = client.recv_packet().await.unwrap().unwrap();
        assert_eq!(reject_reason(&answer), Some(RejectReason::NotPaired));
        assert!(task.await.unwrap().is_err());
        assert!(!service.is_allowed(&key), "the key must not be allowlisted");
        assert_eq!(service.psk(), Some(secret), "the secret must stay armed");
    }

    #[tokio::test]
    async fn a_failed_open_is_rejected_alike_for_allowed_and_unknown_keys() {
        let secret = [0x24u8; TOKEN_LEN];
        let service = armed_service(secret);
        let allowed = DeviceIdentity::generate().unwrap();
        service.allow(allowed.public().noise_public);
        let unknown = DeviceIdentity::generate().unwrap();

        let mut answers = Vec::new();
        for (device, psk, tag) in [(&allowed, None, 11u8), (&unknown, Some(&secret), 12u8)] {
            let session = [tag; SESSION_ID_LEN];
            let (mut client, server) = mem_pair();
            let task = tokio::spawn({
                let service = Arc::clone(&service);
                async move { service.accept(Box::new(server)).await.map(|_| ()) }
            });
            let _channel = client_handshake(&mut client, &service, device, session, psk).await;
            client.send_packet(forged_record(session)).await.unwrap();
            let answer = client.recv_packet().await.unwrap();
            answers.push(answer.as_deref().and_then(reject_reason));
            assert!(task.await.unwrap().is_err());
        }
        assert_eq!(
            answers,
            vec![Some(RejectReason::NotPaired), Some(RejectReason::NotPaired)],
            "a failed Open must not tell an allowed key from an unknown one"
        );
    }

    #[tokio::test]
    async fn an_allowed_device_with_the_secret_leaves_it_armed() {
        let secret = [0x25u8; TOKEN_LEN];
        let service = armed_service(secret);
        let device = DeviceIdentity::generate().unwrap();
        let key = device.public().noise_public;
        service.allow(key);
        let session = [13u8; SESSION_ID_LEN];
        let (mut client, server) = mem_pair();
        let task = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server)).await.map(|_| ()) }
        });
        let mut channel =
            client_handshake(&mut client, &service, &device, session, Some(&secret)).await;
        client
            .send_packet(open_record(&mut channel, session))
            .await
            .unwrap();
        let welcome = client.recv_packet().await.unwrap().unwrap();
        assert_eq!(Packet::decode(&welcome).unwrap().kind, PacketKind::Record);
        assert!(matches!(task.await.unwrap(), Ok(())));
        assert!(service.is_allowed(&key));
        assert_eq!(
            service.psk(),
            Some(secret),
            "an already-paired device must not consume the secret"
        );
    }

    // ---- ADR-091: a long resume grace, and a refused resume says so ----

    fn allowed_service(device: &DeviceIdentity) -> Arc<SecureService> {
        let service = Arc::new(SecureService::new(SecureOptions::new(
            DeviceIdentity::generate().unwrap(),
        )));
        service.allow(device.public().noise_public);
        service
    }

    /// Attaches one path for `session` and returns the client side, the
    /// accept outcome and the ticket token from the daemon's `Welcome`.
    async fn attach(
        service: &Arc<SecureService>,
        device: &DeviceIdentity,
        session: SessionId,
        token: Option<[u8; TOKEN_LEN]>,
    ) -> (
        MemLink,
        SecureChannel,
        Result<AcceptOutcome, SecureError>,
        Option<Vec<u8>>,
    ) {
        let (mut client, server) = mem_pair();
        let task = tokio::spawn({
            let service = Arc::clone(service);
            async move { service.accept(Box::new(server)).await }
        });
        let mut channel = client_handshake(&mut client, service, device, session, None).await;
        client
            .send_packet(open_with_token(&mut channel, session, token))
            .await
            .unwrap();
        let answer = client.recv_packet().await.unwrap();
        let outcome = task.await.unwrap();
        (client, channel, outcome, answer)
    }

    fn welcome_token(channel: &mut SecureChannel, packet: &[u8]) -> [u8; TOKEN_LEN] {
        let packet = Packet::decode(packet).unwrap();
        assert_eq!(packet.kind, PacketKind::Record);
        let plaintext = channel.open(&packet.body).unwrap();
        let record = Record::decode_plaintext(&plaintext).unwrap();
        match Control::decode(&record.payload).unwrap() {
            Control::Welcome { token, .. } => token,
            other => panic!("expected Welcome, got {other:?}"),
        }
    }

    /// Lets the path task notice its link closed and detach.
    async fn settle() {
        for _ in 0..20 {
            tokio::task::yield_now().await;
        }
    }

    #[tokio::test(start_paused = true)]
    async fn an_idle_path_sleeps_until_its_deadline_instead_of_ticking() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [29u8; SESSION_ID_LEN];
        let (mut client, mut channel, outcome, welcome) =
            attach(&service, &device, session, None).await;
        assert!(matches!(outcome, Ok(AcceptOutcome::New(_))));
        welcome_token(&mut channel, &welcome.unwrap());
        settle().await;
        let before = service.path_timer_wakes();
        // Four quiet seconds, under the five-second idle cut: a 25 ms tick
        // woke 160 times here.
        for _ in 0..40 {
            tokio::time::advance(Duration::from_millis(100)).await;
            settle().await;
        }
        let wakes = service.path_timer_wakes() - before;
        assert!(wakes <= 2, "an idle path woke {wakes} times in 4 s");
        // Still alive: a ping is answered.
        let ping = Record::control(&Control::Ping {
            nonce: 9,
            sent_ms: 1,
        });
        let sealed = channel.seal(&ping.encode_plaintext().unwrap()).unwrap();
        client
            .send_packet(
                Packet {
                    kind: PacketKind::Record,
                    session_id: session,
                    body: sealed,
                }
                .encode(),
            )
            .await
            .unwrap();
        let reply = tokio::time::timeout(Duration::from_secs(1), client.recv_packet())
            .await
            .expect("the path answers")
            .unwrap()
            .unwrap();
        let reply = Packet::decode(&reply).unwrap();
        let plaintext = channel.open(&reply.body).unwrap();
        let record = Record::decode_plaintext(&plaintext).unwrap();
        assert!(matches!(
            Control::decode(&record.payload).unwrap(),
            Control::Pong { nonce: 9, .. }
        ));
        assert_eq!(service.attached_path_count(&session), Some(1));
    }

    #[tokio::test(start_paused = true)]
    async fn a_session_detached_for_a_minute_resumes_its_application_loop() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [30u8; SESSION_ID_LEN];
        let (client, mut channel, outcome, welcome) =
            attach(&service, &device, session, None).await;
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("the first path must start a new session");
        };
        let token = welcome_token(&mut channel, &welcome.unwrap());
        drop(client);
        settle().await;
        assert_eq!(service.attached_path_count(&session), Some(0));

        // A phone in the background for a minute: far beyond the old 8 s.
        tokio::time::advance(Duration::from_secs(60)).await;
        let (_client, _channel, outcome, answer) =
            attach(&service, &device, session, Some(token)).await;
        assert!(
            matches!(outcome, Ok(AcceptOutcome::Resumed { session_id }) if session_id == session),
            "a resume within the grace must attach to the running session"
        );
        assert_ne!(
            answer.as_deref().and_then(reject_reason),
            Some(RejectReason::SessionExpired)
        );
        assert!(!handle.closed.load(Ordering::SeqCst));
    }

    /// A held service cuts every path and takes no new one, but keeps the
    /// logical session: its liveness reads detached, and once the hold is
    /// lifted the session resumes on a new path.
    #[tokio::test(start_paused = true)]
    async fn holding_paths_detaches_the_session_without_closing_it() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [41u8; SESSION_ID_LEN];
        let (_client, mut channel, outcome, welcome) =
            attach(&service, &device, session, None).await;
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("the first path must start a new session");
        };
        let token = welcome_token(&mut channel, &welcome.unwrap());
        let liveness = handle.liveness();
        settle().await;
        assert!(liveness.attached());
        assert_eq!(service.attached_paths(), 1);

        service.hold_paths(true);
        settle().await;
        assert!(!liveness.attached(), "the path was cut");
        assert_eq!(service.attached_path_count(&session), Some(0));
        assert!(
            !handle.closed.load(Ordering::SeqCst),
            "the session lives on"
        );
        // No path attaches while held.
        let (mut client, server) = mem_pair();
        let refused = service.accept(Box::new(server)).await;
        assert!(matches!(refused, Err(SecureError::Link(_))));
        drop(client.recv_packet().await);

        service.hold_paths(false);
        let (_client, _channel, outcome, _) = attach(&service, &device, session, Some(token)).await;
        assert!(
            matches!(outcome, Ok(AcceptOutcome::Resumed { session_id }) if session_id == session),
            "the session resumes once the hold is lifted"
        );
        settle().await;
        assert!(liveness.attached());
    }

    #[tokio::test(start_paused = true)]
    async fn a_resume_after_the_grace_is_refused_as_expired() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [31u8; SESSION_ID_LEN];
        let (client, mut channel, outcome, welcome) =
            attach(&service, &device, session, None).await;
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("the first path must start a new session");
        };
        let token = welcome_token(&mut channel, &welcome.unwrap());
        drop(client);
        settle().await;

        tokio::time::advance(Duration::from_secs(121)).await;
        let (_client, _channel, outcome, answer) =
            attach(&service, &device, session, Some(token)).await;
        assert!(outcome.is_err());
        assert_eq!(
            answer.as_deref().and_then(reject_reason),
            Some(RejectReason::SessionExpired),
            "the client must learn the session is gone, not just see a closed socket"
        );
        assert!(
            handle.closed.load(Ordering::SeqCst),
            "an evicted session's application loop is told to stop"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn an_abandoned_session_ends_its_frame_stream_without_any_reconnect() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [34u8; SESSION_ID_LEN];
        let (client, _channel, outcome, _welcome) = attach(&service, &device, session, None).await;
        let Ok(AcceptOutcome::New(mut handle)) = outcome else {
            panic!("new session");
        };
        drop(client);
        settle().await;
        assert_eq!(service.session_count(), 1);

        // Nobody ever connects again. The grace still runs out on its own and
        // the daemon's application loop sees its frame stream end.
        let ended = tokio::time::timeout(Duration::from_secs(125), handle.recv()).await;
        assert!(
            matches!(ended, Ok(None)),
            "the frame stream must end when the grace runs out"
        );
        assert_eq!(service.session_count(), 0);
        assert!(handle.closed.load(Ordering::SeqCst));
        assert!(
            handle.send(AppFrame::text("late")).is_err(),
            "the command loop has exited"
        );
    }

    #[test]
    fn too_many_pending_opens_is_busy_until_a_reservation_drops() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let key = device.public().noise_public;
        let reserve = |id, ticket, proven| {
            service.reserve(
                [id; SESSION_ID_LEN],
                key,
                OpenMode::Legacy,
                ticket,
                proven,
                &mut service.pending.lock().unwrap(),
            )
        };
        let mut held: Vec<_> = (0..service.options().max_detached_per_device)
            .map(|id| {
                if id == 0 {
                    reserve(0, Some([7; TOKEN_LEN]), false).unwrap()
                } else {
                    reserve(id as u8, None, true).unwrap()
                }
            })
            .collect();
        assert!(matches!(reserve(99, None, true), Err(RejectReason::Busy)));
        held.pop();
        assert!(reserve(99, None, true).is_ok());
    }

    #[tokio::test(start_paused = true)]
    async fn the_detached_cap_applies_when_a_path_detaches() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let cap = service.options().max_detached_per_device;
        let mut handles = Vec::new();
        for index in 0..(cap + 1) {
            let session = [60 + index as u8; SESSION_ID_LEN];
            let (client, _channel, outcome, _welcome) =
                attach(&service, &device, session, None).await;
            let Ok(AcceptOutcome::New(handle)) = outcome else {
                panic!("new session");
            };
            handles.push(handle);
            drop(client);
            settle().await;
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        settle().await;
        // No further attach: the last detach alone reclaimed the oldest.
        assert_eq!(service.session_count(), cap);
        let oldest = tokio::time::timeout(Duration::from_secs(1), handles[0].recv()).await;
        assert!(
            matches!(oldest, Ok(None)),
            "the evicted session's stream ends"
        );
        assert!(!handles[cap].closed.load(Ordering::SeqCst));
    }

    #[tokio::test]
    async fn a_wrong_token_is_refused_as_expired() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [32u8; SESSION_ID_LEN];
        let (client, _channel, outcome, _welcome) = attach(&service, &device, session, None).await;
        assert!(matches!(outcome, Ok(AcceptOutcome::New(_))));
        drop(client);
        // A stale ticket for a session id the daemon still holds, and a
        // ticket for one it never knew, get the same answer.
        for session in [session, [33u8; SESSION_ID_LEN]] {
            let (_client, _channel, outcome, answer) =
                attach(&service, &device, session, Some([0x42; TOKEN_LEN])).await;
            assert!(outcome.is_err());
            assert_eq!(
                answer.as_deref().and_then(reject_reason),
                Some(RejectReason::SessionExpired)
            );
        }
    }

    #[tokio::test(start_paused = true)]
    async fn one_device_holds_a_bounded_number_of_detached_sessions() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let cap = service.options().max_detached_per_device;
        let mut handles = Vec::new();
        for index in 0..(cap + 3) {
            let session = [40 + index as u8; SESSION_ID_LEN];
            let (client, _channel, outcome, _welcome) =
                attach(&service, &device, session, None).await;
            let Ok(AcceptOutcome::New(handle)) = outcome else {
                panic!("new session");
            };
            handles.push(handle);
            drop(client);
            settle().await;
            tokio::time::advance(Duration::from_secs(1)).await;
        }
        // One more attach runs the eviction; it is live, so it does not count.
        let (_client, _channel, _outcome, _welcome) =
            attach(&service, &device, [90u8; SESSION_ID_LEN], None).await;
        assert_eq!(service.session_count(), cap + 1);
        // The oldest were reclaimed, the newest kept.
        assert!(handles[0].closed.load(Ordering::SeqCst));
        assert!(!handles[cap + 2].closed.load(Ordering::SeqCst));
    }

    // ---- round 2: a busy detached session keeps its grace; bounded writes ----

    #[tokio::test(start_paused = true)]
    async fn a_busy_session_keeps_queueing_while_its_device_is_away() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [70u8; SESSION_ID_LEN];
        let (client, mut channel, outcome, welcome) =
            attach(&service, &device, session, None).await;
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("new session");
        };
        let token = welcome_token(&mut channel, &welcome.unwrap());
        drop(client);
        settle().await;

        // More than the 1024-record window while nobody acknowledges.
        let total = crate::session::DEFAULT_WINDOW_RECORDS + 200;
        for index in 0..total {
            handle
                .send(AppFrame::text(format!("frame-{index}")))
                .unwrap();
        }
        settle().await;
        assert!(
            !handle.closed.load(Ordering::SeqCst),
            "a full window while detached must not end the session"
        );

        // The device comes back within the grace and acknowledges as it reads.
        // Like a real client it reports that it has received nothing yet
        // (`recv_next` 1), so the daemon keeps its whole window.
        tokio::time::advance(Duration::from_secs(30)).await;
        let (mut client, server) = mem_pair();
        let accept = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server)).await }
        });
        let mut channel = client_handshake(&mut client, &service, &device, session, None).await;
        let open = Record::control(&Control::Open {
            token: Some(token),
            recv_next: 1,
            send_next: 1,
            mode: OpenMode::Legacy,
        });
        client
            .send_packet(
                Packet {
                    kind: PacketKind::Record,
                    session_id: session,
                    body: channel.seal(&open.encode_plaintext().unwrap()).unwrap(),
                }
                .encode(),
            )
            .await
            .unwrap();
        let welcome = client.recv_packet().await.unwrap();
        assert!(matches!(
            accept.await.unwrap(),
            Ok(AcceptOutcome::Resumed { .. })
        ));
        let mut received = std::collections::BTreeMap::new();
        // Every sequenced record counts toward the cumulative ack, control
        // records (the Welcome) included.
        let mut seen = std::collections::BTreeSet::new();
        let mut packet = welcome;
        while received.len() < total {
            let Some(bytes) = packet.take() else {
                packet = tokio::time::timeout(Duration::from_secs(5), client.recv_packet())
                    .await
                    .unwrap_or_else(|_| panic!("stalled after {} frames", received.len()))
                    .unwrap();
                continue;
            };
            let decoded = Packet::decode(&bytes).unwrap();
            let plaintext = channel.open(&decoded.body).unwrap();
            let record = Record::decode_plaintext(&plaintext).unwrap();
            if record.seq > 0 {
                seen.insert(record.seq);
            }
            if record.kind == RecordKind::Data {
                received.insert(record.seq, String::from_utf8(record.payload).unwrap());
                let contiguous = seen
                    .iter()
                    .zip(1u64..)
                    .take_while(|(seq, expected)| **seq == *expected)
                    .count() as u64;
                let ack = Record::ack(contiguous, 0);
                let sealed = channel.seal(&ack.encode_plaintext().unwrap()).unwrap();
                client
                    .send_packet(
                        Packet {
                            kind: PacketKind::Record,
                            session_id: session,
                            body: sealed,
                        }
                        .encode(),
                    )
                    .await
                    .unwrap();
            }
        }
        let texts: Vec<String> = received.into_values().collect();
        let expected: Vec<String> = (0..total).map(|index| format!("frame-{index}")).collect();
        assert_eq!(texts, expected, "every frame arrives once, in order");
    }

    #[tokio::test(start_paused = true)]
    async fn only_a_full_overflow_ends_a_detached_session() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [71u8; SESSION_ID_LEN];
        let (client, _channel, outcome, _welcome) = attach(&service, &device, session, None).await;
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("new session");
        };
        drop(client);
        settle().await;
        let window = crate::session::DEFAULT_WINDOW_RECORDS;
        let cap = service.options().max_overflow_frames;
        for index in 0..(window + cap) {
            handle.send(AppFrame::text(format!("f{index}"))).unwrap();
        }
        settle().await;
        assert!(!handle.closed.load(Ordering::SeqCst));
        let _ = handle.send(AppFrame::text("one too many"));
        settle().await;
        assert!(handle.closed.load(Ordering::SeqCst));
    }

    #[tokio::test(start_paused = true)]
    async fn an_oversized_frame_ends_the_session_whether_or_not_the_window_is_full() {
        for fill_window in [false, true] {
            let device = DeviceIdentity::generate().unwrap();
            let service = allowed_service(&device);
            let session = [if fill_window { 73u8 } else { 74u8 }; SESSION_ID_LEN];
            let (client, _channel, outcome, _welcome) =
                attach(&service, &device, session, None).await;
            let Ok(AcceptOutcome::New(handle)) = outcome else {
                panic!("new session");
            };
            drop(client);
            settle().await;
            if fill_window {
                for index in 0..crate::session::DEFAULT_WINDOW_RECORDS + 5 {
                    handle.send(AppFrame::text(format!("f{index}"))).unwrap();
                }
                settle().await;
                assert!(!handle.closed.load(Ordering::SeqCst));
            }
            let _ = handle.send(AppFrame::binary(vec![0u8; DEFAULT_MAX_FRAME_BYTES + 1]));
            settle().await;
            assert!(
                handle.closed.load(Ordering::SeqCst),
                "fill_window={fill_window}: an oversized frame never waits in the overflow"
            );
        }
    }

    /// A link whose writes hang forever once `stuck` is set.
    struct StuckLink {
        inner: MemLink,
        stuck: Arc<AtomicBool>,
    }

    #[async_trait]
    impl Link for StuckLink {
        async fn send_packet(&mut self, packet: Vec<u8>) -> Result<(), LinkError> {
            if self.stuck.load(Ordering::SeqCst) {
                std::future::pending::<()>().await;
            }
            self.inner.send_packet(packet).await
        }
        async fn recv_packet(&mut self) -> Result<Option<Vec<u8>>, LinkError> {
            self.inner.recv_packet().await
        }
    }

    #[tokio::test(start_paused = true)]
    async fn a_half_open_socket_cannot_hold_a_closed_session_open() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [72u8; SESSION_ID_LEN];
        let (mut client, server) = mem_pair();
        let stuck = Arc::new(AtomicBool::new(false));
        let task = tokio::spawn({
            let service = Arc::clone(&service);
            let link = StuckLink {
                inner: server,
                stuck: Arc::clone(&stuck),
            };
            async move { service.accept(Box::new(link)).await }
        });
        let mut channel = client_handshake(&mut client, &service, &device, session, None).await;
        client
            .send_packet(open_with_token(&mut channel, session, None))
            .await
            .unwrap();
        let _welcome = client.recv_packet().await.unwrap();
        let Ok(AcceptOutcome::New(handle)) = task.await.unwrap() else {
            panic!("new session");
        };
        // From now on the socket takes no writes, and the peer stays silent
        // without closing it: a half-open connection.
        stuck.store(true, Ordering::SeqCst);
        let (sender, mut frames) = handle.into_parts();
        // The application closes the session: the path task tries to send
        // `Close` on a socket that never takes it.
        sender.close();
        let ended = tokio::time::timeout(Duration::from_secs(15), frames.recv()).await;
        assert!(
            matches!(ended, Ok(None)),
            "the path task must give up on the write, releasing the session"
        );
        drop(client);
    }

    #[tokio::test]
    async fn one_rtt_plain_ik_establishes_without_separate_open_record() {
        check_one_rtt_open(false).await;
    }

    #[tokio::test(start_paused = true)]
    async fn relay_handshake_and_proof_allow_a_slow_shared_link() {
        check_one_rtt_open(true).await;
    }

    async fn check_one_rtt_open(relay: bool) {
        use crate::engine::{Effect, EngineConfig, PathSpec, TransportEngine};
        use rein_protocol::TransportPathKind;

        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [81u8; SESSION_ID_LEN];
        let (mut client_link, mut server_link) = mem_pair();
        server_link.relay = relay;
        let accept = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server_link)).await }
        });
        if relay {
            tokio::task::yield_now().await;
            tokio::time::advance(Duration::from_secs(12)).await;
            tokio::task::yield_now().await;
            assert!(!accept.is_finished());
        }

        let mut engine = TransportEngine::new(EngineConfig::new(
            session,
            device.clone(),
            service.public_identity().noise_public,
        ))
        .unwrap();
        let path = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        let effects = engine.on_path_open(path, 10).unwrap();
        let msg1 = effects
            .iter()
            .find_map(|e| match e {
                Effect::Send { packet, .. } => Some(packet.clone()),
                _ => None,
            })
            .expect("msg1");
        client_link.send_packet(msg1).await.unwrap();

        let msg2 = client_link.recv_packet().await.unwrap().expect("msg2");
        assert_eq!(Packet::decode(&msg2).unwrap().kind, PacketKind::Handshake);
        if relay {
            tokio::time::advance(Duration::from_secs(15)).await;
            assert!(!accept.is_finished());
            assert_eq!(service.session_count(), 0);
        }
        let effects = engine.on_packet(path, &msg2, 45).unwrap();
        assert!(
            effects.iter().any(|e| matches!(e, Effect::Established(_))),
            "client should establish on msg2 in 1 RTT without sending Control::Open"
        );
        // Forward the bare Ack proof-of-liveness emitted ahead of `Established`
        // so the daemon confirms `ee` possession and creates the session handle.
        for effect in &effects {
            if let Effect::Send { packet, .. } = effect {
                client_link.send_packet(packet.clone()).await.unwrap();
            }
        }
        assert_eq!(engine.path_rtt(path), Some(35));

        let Ok(AcceptOutcome::New(mut handle)) = accept.await.unwrap() else {
            panic!("expected new session");
        };
        let send_effects = engine.send(AppFrame::text("ping"), 50).unwrap();
        for effect in send_effects {
            if let Effect::Send { packet, .. } = effect {
                client_link.send_packet(packet).await.unwrap();
            }
        }
        let received = handle.recv().await.expect("frame");
        assert_eq!(received, AppFrame::text("ping"));

        if relay {
            // The browser may hold its engine clock below the first retry
            // for an entire upload. Never tick that clock here. Each stream
            // exceeds one relay window, so progress needs the Pong headers.
            for chunk in 0..2 {
                let upload = AppFrame::binary(vec![chunk; 32 * 1024]);
                for effect in engine.send(upload.clone(), 50).unwrap() {
                    if let Effect::Send { packet, .. } = effect {
                        client_link.send_packet(packet).await.unwrap();
                    }
                }
                assert_eq!(handle.recv().await, Some(upload));
                for _ in 0..240 {
                    handle.send(AppFrame::text("reply")).unwrap();
                }
                let mut delivered = 0;
                while delivered < 240 {
                    let packet =
                        tokio::time::timeout(Duration::from_millis(200), client_link.recv_packet())
                            .await
                            .expect("the stream must not wait for a retransmit")
                            .unwrap()
                            .unwrap();
                    for effect in engine.on_packet(path, &packet, 50).unwrap() {
                        match effect {
                            Effect::Frame(frame) => {
                                assert_eq!(frame, AppFrame::text("reply"));
                                delivered += 1;
                            }
                            Effect::Send { packet, .. } => {
                                client_link.send_packet(packet).await.unwrap();
                            }
                            _ => {}
                        }
                    }
                }
            }
        }
    }

    #[tokio::test]
    async fn new_client_falls_back_to_two_rtt_against_2_7_0_daemon() {
        use crate::engine::{Effect, EngineConfig, PathSpec, TransportEngine};
        use rein_protocol::TransportPathKind;

        let device = DeviceIdentity::generate().unwrap();
        let daemon = DeviceIdentity::generate().unwrap();
        let session = [82u8; SESSION_ID_LEN];

        let mut engine = TransportEngine::new(EngineConfig::new(
            session,
            device.clone(),
            daemon.public().noise_public,
        ))
        .unwrap();
        let path = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        let effects = engine.on_path_open(path, 10).unwrap();
        let msg1 = effects
            .iter()
            .find_map(|e| match e {
                Effect::Send { packet, .. } => Some(packet.clone()),
                _ => None,
            })
            .expect("msg1");
        let msg1_body = Packet::decode(&msg1).unwrap().body;

        // Simulate a 2.7.0 responder: calls `Handshake::read` which discards the
        // msg1 payload and emits an empty-payload msg2.
        let mut responder = Handshake::start_responder(&HandshakeConfig {
            session_id: &session,
            local_static: daemon.noise_secret(),
            remote_static: None,
            psk: None,
        })
        .unwrap();
        let msg2_body = responder.read(&msg1_body).unwrap().expect("msg2");
        let mut server_channel = responder.into_channel(RekeyLimits::default()).unwrap();

        let msg2 = Packet {
            kind: PacketKind::Handshake,
            session_id: session,
            body: msg2_body,
        }
        .encode();
        let effects = engine.on_packet(path, &msg2, 30).unwrap();
        assert!(
            !engine.is_established(),
            "must wait for Welcome from 2.7.0 daemon"
        );
        let open_pkt = effects
            .iter()
            .find_map(|e| match e {
                Effect::Send { packet, .. } => Some(packet.clone()),
                _ => None,
            })
            .expect("fallback Control::Open record");
        let decoded = Packet::decode(&open_pkt).unwrap();
        assert_eq!(decoded.kind, PacketKind::Record);
        let pt = server_channel.open(&decoded.body).unwrap();
        let rec = Record::decode_plaintext(&pt).unwrap();
        assert!(matches!(
            Control::decode(&rec.payload).unwrap(),
            Control::Open { token: None, .. }
        ));
    }

    #[tokio::test]
    async fn one_rtt_stale_resume_rejects_session_expired_on_msg1() {
        use crate::engine::{
            Effect, EngineConfig, PathSpec, SESSION_EXPIRED_REASON, TransportEngine,
        };
        use rein_protocol::TransportPathKind;

        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [83u8; SESSION_ID_LEN];
        let (mut client_link, server_link) = mem_pair();
        let accept = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server_link)).await }
        });

        let mut cfg = EngineConfig::new(
            session,
            device.clone(),
            service.public_identity().noise_public,
        );
        cfg.resume = Some(ResumeTicket {
            session_id: session,
            token: [9u8; TOKEN_LEN],
        });
        let mut engine = TransportEngine::new(cfg).unwrap();
        let path = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        let effects = engine.on_path_open(path, 0).unwrap();
        let msg1 = effects
            .iter()
            .find_map(|e| match e {
                Effect::Send { packet, .. } => Some(packet.clone()),
                _ => None,
            })
            .expect("msg1");
        client_link.send_packet(msg1).await.unwrap();

        let reject_pkt = client_link.recv_packet().await.unwrap().expect("reject");
        let decoded = Packet::decode(&reject_pkt).unwrap();
        assert_eq!(decoded.kind, PacketKind::Reject);
        assert_eq!(decoded.body, vec![RejectReason::SessionExpired as u8]);

        let effects = engine.on_packet(path, &reject_pkt, 20).unwrap();
        assert!(effects.iter().any(|e| matches!(
            e,
            Effect::Closed { reason } if reason == SESSION_EXPIRED_REASON
        )));
        assert!(matches!(accept.await.unwrap(), Err(SecureError::NotPaired)));
    }

    #[tokio::test(start_paused = true)]
    async fn half_open_old_path_cannot_steal_outbound_frames_from_resumed_path() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [84u8; SESSION_ID_LEN];

        // Path 1 connects and then goes half-open (takes writes into a blackhole).
        let (mut client1, server1) = mem_pair();
        let accept1 = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server1)).await }
        });
        let mut ch1 = client_handshake(&mut client1, &service, &device, session, None).await;
        client1
            .send_packet(open_with_token(&mut ch1, session, None))
            .await
            .unwrap();
        let _w1 = client1.recv_packet().await.unwrap().expect("welcome 1");
        let Ok(AcceptOutcome::New(handle)) = accept1.await.unwrap() else {
            panic!("expected new session");
        };
        let token = handle.ticket.token;

        // Path 2 resumes while Path 1 is still attached on the server, and sends
        // a request on Path 2.
        let (mut client2, server2) = mem_pair();
        let accept2 = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server2)).await }
        });
        let mut ch2 = client_handshake(&mut client2, &service, &device, session, None).await;
        client2
            .send_packet(open_with_token(&mut ch2, session, Some(token)))
            .await
            .unwrap();
        let w2 = client2.recv_packet().await.unwrap().expect("welcome 2");
        let _ = ch2.open(&Packet::decode(&w2).unwrap().body).unwrap();
        assert!(matches!(
            accept2.await.unwrap(),
            Ok(AcceptOutcome::Resumed { .. })
        ));

        // Server sends an outbound reply: it MUST go to Path 2 (active_path),
        // NOT get stolen by the older half-open Path 1.
        handle.send(AppFrame::text("reply-on-path-2")).unwrap();
        let pkt = tokio::time::timeout(Duration::from_millis(200), client2.recv_packet())
            .await
            .expect("path 2 should receive the reply immediately")
            .unwrap()
            .expect("packet");
        let pt = ch2.open(&Packet::decode(&pkt).unwrap().body).unwrap();
        let rec = Record::decode_plaintext(&pt).unwrap();
        assert_eq!(rec.payload, b"reply-on-path-2");
        drop(client1);
        drop(client2);
        drop(handle);
    }

    #[tokio::test]
    async fn replayed_ik_message_1_carrying_open_cannot_affect_a_live_session() {
        use crate::engine::{Effect, EngineConfig, PathSpec, TransportEngine};
        use rein_protocol::TransportPathKind;

        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [85u8; SESSION_ID_LEN];

        // 1. Real client establishes a 1-RTT session on link 1.
        let (mut client1, server1) = mem_pair();
        let accept1 = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server1)).await }
        });
        let mut engine = TransportEngine::new(EngineConfig::new(
            session,
            device.clone(),
            service.public_identity().noise_public,
        ))
        .unwrap();
        let path1 = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        let open_effects = engine.on_path_open(path1, 10).unwrap();
        let captured_new_msg1 = open_effects
            .iter()
            .find_map(|e| match e {
                Effect::Send { packet, .. } => Some(packet.clone()),
                _ => None,
            })
            .expect("new msg1");
        client1
            .send_packet(captured_new_msg1.clone())
            .await
            .unwrap();
        let msg2 = client1.recv_packet().await.unwrap().expect("msg2");
        let effects = engine.on_packet(path1, &msg2, 20).unwrap();
        for effect in &effects {
            if let Effect::Send { packet, .. } = effect {
                client1.send_packet(packet.clone()).await.unwrap();
            }
        }
        let ticket = effects
            .iter()
            .find_map(|e| match e {
                Effect::Established(t) => Some(*t),
                _ => None,
            })
            .expect("ticket");
        let Ok(AcceptOutcome::New(mut handle)) = accept1.await.unwrap() else {
            panic!("expected new session");
        };

        // Real client sends frame 1 so the session has live counters (seq=2).
        for e in engine.send(AppFrame::text("before-replay"), 25).unwrap() {
            if let Effect::Send { packet, .. } = e {
                client1.send_packet(packet).await.unwrap();
            }
        }
        assert_eq!(handle.recv().await, Some(AppFrame::text("before-replay")));

        // Snapshot live session state before any replay arrives.
        let (attached_before, active_before, recv_before, token_before) = {
            let sessions = service.sessions.lock().unwrap();
            let ep = sessions.get(&session).unwrap();
            let guard = lock(&ep.session);
            (
                guard.attached.clone(),
                guard.active_path,
                guard.layer.recv_next(),
                guard.token,
            )
        };

        // 2. Attacker replays the captured `New` msg1 against the live session.
        let (mut replay_new_client, replay_new_server) = mem_pair();
        let replay_new_accept = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(replay_new_server)).await }
        });
        replay_new_client
            .send_packet(captured_new_msg1)
            .await
            .unwrap();
        assert!(
            replay_new_accept.await.unwrap().is_err(),
            "replayed New msg1 must be rejected without touching the live session"
        );

        // 3. Attacker captures and replays a valid 1-RTT Resume msg1 (carrying
        // the real ticket and stale sequence numbers recv_next=1, send_next=1)
        // without knowing the ephemeral key to send a transport record.
        let resume_open_payload = crate::wire::encode_handshake_open(&Control::Open {
            token: Some(ticket.token),
            recv_next: 1,
            send_next: 1,
            mode: OpenMode::Fresh(0xDEAD_BEEF),
        });
        let (_attacker_hs, captured_resume_msg1_body) = Handshake::start_initiator_with_payload(
            &HandshakeConfig {
                session_id: &session,
                local_static: device.noise_secret(),
                remote_static: Some(&service.public_identity().noise_public),
                psk: None,
            },
            &resume_open_payload,
        )
        .unwrap();
        let captured_resume_msg1 = Packet {
            kind: PacketKind::Handshake,
            session_id: session,
            body: captured_resume_msg1_body,
        }
        .encode();

        let (mut attacker_client, attacker_server) = mem_pair();
        let attacker_accept = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(attacker_server)).await }
        });
        attacker_client
            .send_packet(captured_resume_msg1)
            .await
            .unwrap();
        let _msg2 = attacker_client.recv_packet().await.unwrap().expect("msg2");
        let _ = attacker_accept.await.unwrap();
        // Attacker sends a bogus transport record (cannot authenticate without `ee`).
        attacker_client
            .send_packet(
                Packet {
                    kind: PacketKind::Record,
                    session_id: session,
                    body: vec![0xaa; 64],
                }
                .encode(),
            )
            .await
            .unwrap();
        drop(attacker_client);
        tokio::task::yield_now().await;

        // Verify live session state is 100% untouched.
        let (attached_after, active_after, recv_after, token_after) = {
            let sessions = service.sessions.lock().unwrap();
            let ep = sessions.get(&session).unwrap();
            let guard = lock(&ep.session);
            (
                guard.attached.clone(),
                guard.active_path,
                guard.layer.recv_next(),
                guard.token,
            )
        };
        assert_eq!(attached_after, attached_before);
        assert_eq!(active_after, active_before);
        assert_eq!(recv_after, recv_before);
        assert_eq!(token_after, token_before);

        // 4. Real client continues sending AND receiving on path 1 unaffected.
        for e in engine.send(AppFrame::text("after-replay"), 40).unwrap() {
            if let Effect::Send { packet, .. } = e {
                client1.send_packet(packet).await.unwrap();
            }
        }
        assert_eq!(handle.recv().await, Some(AppFrame::text("after-replay")));
        handle.send(AppFrame::text("server-reply")).unwrap();
        let deadline = Instant::now() + Duration::from_secs(2);
        let mut got_reply = false;
        while !got_reply {
            let srv_pkt = tokio::time::timeout_at(deadline, client1.recv_packet())
                .await
                .expect("real client must receive server reply without delay")
                .unwrap()
                .expect("packet");
            let recv_effects = engine.on_packet(path1, &srv_pkt, 50).unwrap();
            if recv_effects
                .iter()
                .any(|e| matches!(e, Effect::Frame(f) if f == &AppFrame::text("server-reply")))
            {
                got_reply = true;
            }
        }
        assert!(got_reply);
    }

    #[tokio::test(start_paused = true)]
    async fn delayed_multipath_resume_cannot_rewind_live_session_or_duplicate_writes() {
        use crate::engine::{Effect, EngineConfig, PathSpec, TransportEngine};
        use rein_protocol::TransportPathKind;

        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [86u8; SESSION_ID_LEN];

        // 1. Establish path A via 1-RTT New (positions are (1, 1)).
        let (mut client_a, server_a) = mem_pair();
        let accept_a = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server_a)).await }
        });
        let cfg = EngineConfig::new(
            session,
            device.clone(),
            service.public_identity().noise_public,
        );
        let mut engine = TransportEngine::new(cfg).unwrap();
        let path_a = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        for e in engine.on_path_open(path_a, 0).unwrap() {
            if let Effect::Send { packet, .. } = e {
                client_a.send_packet(packet).await.unwrap();
            }
        }
        let msg2_a = client_a.recv_packet().await.unwrap().expect("msg2 a");
        for e in engine.on_packet(path_a, &msg2_a, 10).unwrap() {
            if let Effect::Send { packet, .. } = e {
                client_a.send_packet(packet).await.unwrap();
            }
        }
        let Ok(AcceptOutcome::New(mut handle)) = accept_a.await.unwrap() else {
            panic!("expected new session");
        };

        // 2. Path B starts a 1-RTT resume while positions are still (1, 1),
        //    captures msg2, and holds its proof record back in flight.
        let (mut client_b, server_b) = mem_pair();
        let accept_b = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server_b)).await }
        });
        let path_b = engine.add_path(PathSpec {
            kind: TransportPathKind::Relay,
            endpoint: "relay".into(),
        });
        for e in engine.on_path_open(path_b, 20).unwrap() {
            if let Effect::Send { packet, .. } = e {
                client_b.send_packet(packet).await.unwrap();
            }
        }
        let msg2_b = client_b.recv_packet().await.unwrap().expect("msg2 b");
        assert!(matches!(
            accept_b.await.unwrap(),
            Ok(AcceptOutcome::Resumed { .. })
        ));

        // 3. While path B's proof is delayed, path A advances BOTH directions:
        //    client sends write-1 (seq 1), daemon delivers it, replies with
        //    reply-1 (seq 1), client receives and acks reply-1, and daemon
        //    queues event-2 (seq 2, unacked).
        for e in engine.send(AppFrame::text("write-1"), 30).unwrap() {
            if let Effect::Send { packet, .. } = e {
                client_a.send_packet(packet).await.unwrap();
            }
        }
        assert_eq!(handle.recv().await, Some(AppFrame::text("write-1")));

        handle.send(AppFrame::text("reply-1")).unwrap();
        let reply1_pkt = client_a.recv_packet().await.unwrap().expect("reply-1 pkt");
        let reply1_effects = engine.on_packet(path_a, &reply1_pkt, 40).unwrap();
        assert!(
            reply1_effects
                .iter()
                .any(|e| matches!(e, Effect::Frame(f) if f == &AppFrame::text("reply-1")))
        );
        // Send an ack on path A so reply-1 leaves the server's unacked window.
        for e in engine.tick(200) {
            if let Effect::Send { packet, .. } = e {
                client_a.send_packet(packet).await.unwrap();
            }
        }
        tokio::time::advance(Duration::from_millis(50)).await;
        tokio::task::yield_now().await;

        // Server queues event-2 (seq 2) while path A is held off from reading it.
        handle.send(AppFrame::text("event-2")).unwrap();
        tokio::task::yield_now().await;

        // 4. Now deliver path B's delayed msg2 (carrying stale Welcome(1, 1))
        //    and send path B's proof record to the daemon!
        let mut proof_b = Vec::new();
        for e in engine.on_packet(path_b, &msg2_b, 260).unwrap() {
            if let Effect::Send { path, packet } = e
                && path == path_b
            {
                proof_b.push(packet);
            }
        }
        assert!(!proof_b.is_empty(), "path B emits its proof record");
        for pkt in proof_b {
            client_b.send_packet(pkt).await.unwrap();
        }
        tokio::time::advance(Duration::from_millis(50)).await;
        tokio::task::yield_now().await;

        // Server positions MUST NOT have rewound to (1, 1), and event-2 MUST
        // still be retained (next_seq == 3, recv_next == 2).
        {
            let sessions = service.sessions.lock().unwrap();
            let ep = sessions.get(&session).unwrap();
            let guard = lock(&ep.session);
            assert!(
                guard.layer.recv_next() >= 2,
                "delayed resume must not rewind server recv_next (got {})",
                guard.layer.recv_next()
            );
            assert!(
                guard.layer.next_seq() >= 3,
                "delayed resume must not rewind server next_seq (got {})",
                guard.layer.next_seq()
            );
            assert_eq!(
                guard.layer.oldest_unacked(),
                Some(2),
                "unacked event-2 must stay in the outbound window"
            );
        }

        // 5. Send write-2 (seq 2); it must arrive immediately without waiting
        //    for a rewound seq 1.
        for e in engine.send(AppFrame::text("write-2"), 320).unwrap() {
            if let Effect::Send { path, packet } = e {
                if path == path_a {
                    client_a.send_packet(packet).await.unwrap();
                } else {
                    client_b.send_packet(packet).await.unwrap();
                }
            }
        }
        assert_eq!(
            tokio::time::timeout(Duration::from_secs(1), handle.recv())
                .await
                .expect("write-2 arrives cleanly"),
            Some(AppFrame::text("write-2")),
            "write-1 must not execute twice and write-2 must not stall"
        );

        // 6. event-2 must arrive exactly once across A/B (retained output).
        let mut received_event2 = 0usize;
        for (path, link) in [(path_a, &mut client_a), (path_b, &mut client_b)] {
            while let Ok(Ok(Some(pkt))) =
                tokio::time::timeout(Duration::from_millis(50), link.recv_packet()).await
            {
                for e in engine.on_packet(path, &pkt, 400).unwrap() {
                    if let Effect::Frame(f) = e
                        && f == AppFrame::text("event-2")
                    {
                        received_event2 += 1;
                    }
                }
            }
        }
        assert_eq!(
            received_event2, 1,
            "event-2 must be retained and delivered exactly once"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn one_rtt_resume_with_stuck_link_detaches_within_write_timeout() {
        use crate::engine::{Effect, EngineConfig, PathSpec, TransportEngine};
        use rein_protocol::TransportPathKind;

        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [87u8; SESSION_ID_LEN];

        // 1. Establish path 1 via 1-RTT New, then close it so the session detaches.
        let (mut client1, server1) = mem_pair();
        let accept1 = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server1)).await }
        });
        let cfg = EngineConfig::new(
            session,
            device.clone(),
            service.public_identity().noise_public,
        );
        let mut engine = TransportEngine::new(cfg).unwrap();
        let path1 = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        for e in engine.on_path_open(path1, 0).unwrap() {
            if let Effect::Send { packet, .. } = e {
                client1.send_packet(packet).await.unwrap();
            }
        }
        let msg2 = client1.recv_packet().await.unwrap().expect("msg2");
        for e in engine.on_packet(path1, &msg2, 10).unwrap() {
            if let Effect::Send { packet, .. } = e {
                client1.send_packet(packet).await.unwrap();
            }
        }
        let Ok(AcceptOutcome::New(handle)) = accept1.await.unwrap() else {
            panic!("expected new session");
        };
        drop(client1);
        tokio::time::advance(Duration::from_millis(50)).await;
        tokio::task::yield_now().await;

        // Queue pending outbound output while detached.
        handle.send(AppFrame::text("pending-replay")).unwrap();
        tokio::task::yield_now().await;

        // 2. Resume on path 2 over a `StuckLink` that hangs on writes once the
        //    first flush starts after proof arrives.
        let (mut client2, server2) = mem_pair();
        let stuck = Arc::new(AtomicBool::new(false));
        let accept2 = tokio::spawn({
            let service = Arc::clone(&service);
            let link = StuckLink {
                inner: server2,
                stuck: Arc::clone(&stuck),
            };
            async move { service.accept(Box::new(link)).await }
        });
        let path2 = engine.add_path(PathSpec {
            kind: TransportPathKind::Relay,
            endpoint: "relay".into(),
        });
        for e in engine.on_path_open(path2, 60).unwrap() {
            if let Effect::Send { packet, .. } = e {
                client2.send_packet(packet).await.unwrap();
            }
        }
        let msg2_b = client2.recv_packet().await.unwrap().expect("msg2 b");
        assert!(matches!(
            accept2.await.unwrap(),
            Ok(AcceptOutcome::Resumed { .. })
        ));

        // Freeze writes on path 2 BEFORE sending the proof record so the first
        // replay write inside `finish_open` hits the stuck socket.
        stuck.store(true, Ordering::SeqCst);
        for e in engine.on_packet(path2, &msg2_b, 70).unwrap() {
            if let Effect::Send { path, packet } = e
                && path == path2
            {
                client2.send_packet(packet).await.unwrap();
            }
        }

        // Advance past `path_timeout * 2` (10 s) and assert the stuck path
        // detached cleanly and released `LivePath`.
        let detached = tokio::time::timeout(Duration::from_secs(15), async {
            loop {
                tokio::time::sleep(Duration::from_millis(200)).await;
                if service.attached_path_count(&session) == Some(0) {
                    break;
                }
            }
        })
        .await;
        assert!(
            detached.is_ok(),
            "a 1-RTT resume whose first flush hangs must detach within the write bound"
        );
        drop(client2);
        drop(handle);
    }

    #[tokio::test(start_paused = true)]
    async fn replayed_one_rtt_new_msg1_never_creates_app_session() {
        use crate::engine::{Effect, EngineConfig, PathSpec, TransportEngine};
        use rein_protocol::TransportPathKind;

        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [88u8; SESSION_ID_LEN];

        // Capture a valid plain-IK 1-RTT New msg1.
        let cfg = EngineConfig::new(
            session,
            device.clone(),
            service.public_identity().noise_public,
        );
        let mut engine = TransportEngine::new(cfg).unwrap();
        let path = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        let msg1 = engine
            .on_path_open(path, 0)
            .unwrap()
            .into_iter()
            .find_map(|e| match e {
                Effect::Send { packet, .. } => Some(packet),
                _ => None,
            })
            .expect("msg1");

        // Attacker replays msg1 and sends a bogus transport record (or closes).
        // A silent first attempt releases its reservation on timeout.
        let (mut silent, server) = mem_pair();
        let timeout = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(server)).await }
        });
        silent.send_packet(msg1.clone()).await.unwrap();
        silent.recv_packet().await.unwrap().unwrap();
        assert_eq!(service.pending.lock().unwrap().len(), 1);
        tokio::time::advance(service.options.handshake_timeout).await;
        assert!(timeout.await.unwrap().is_err());
        assert!(service.pending.lock().unwrap().is_empty());
        let (mut attacker_client, attacker_server) = mem_pair();
        let accept = tokio::spawn({
            let service = Arc::clone(&service);
            async move { service.accept(Box::new(attacker_server)).await }
        });
        attacker_client.send_packet(msg1).await.unwrap();
        let _msg2 = attacker_client.recv_packet().await.unwrap().expect("msg2");
        assert_eq!(
            service.session_count(),
            0,
            "1-RTT New must not register a session before the first record decrypts"
        );
        attacker_client
            .send_packet(
                Packet {
                    kind: PacketKind::Record,
                    session_id: session,
                    body: vec![0x55; 64],
                }
                .encode(),
            )
            .await
            .unwrap();
        let outcome = accept.await.unwrap();
        assert!(
            matches!(outcome, Err(SecureError::Rejected(RejectReason::NotPaired))),
            "forged proof must fail accept without returning AcceptOutcome::New"
        );
        assert_eq!(service.session_count(), 0);
    }

    mod resume_races {
        use super::*;
        use crate::engine::{
            Effect, EngineConfig, PathSpec, SESSION_EXPIRED_REASON, TransportEngine,
        };
        use rein_protocol::TransportPathKind;

        const ID: SessionId = [90; SESSION_ID_LEN];

        fn setup() -> (Arc<SecureService>, EngineConfig) {
            let device = DeviceIdentity::generate().unwrap();
            let service = allowed_service(&device);
            let config = EngineConfig::new(ID, device, service.public_identity().noise_public);
            (service, config)
        }

        fn candidate(engine: &mut TransportEngine, kind: TransportPathKind) -> PathId {
            engine.add_path(PathSpec {
                kind,
                endpoint: "local".into(),
            })
        }

        // Split the first flight, Welcome delivery and proof so each test
        // controls exactly where another path can make progress.
        struct Dial {
            id: PathId,
            link: MemLink,
            accept: tokio::task::JoinHandle<Result<AcceptOutcome, SecureError>>,
        }

        impl Dial {
            fn open(service: &Arc<SecureService>, id: PathId, msg1: Vec<u8>) -> Self {
                let (link, server) = mem_pair();
                link.tx.send(msg1).unwrap();
                let service = Arc::clone(service);
                let accept = tokio::spawn(async move { service.accept(Box::new(server)).await });
                Self { id, link, accept }
            }

            async fn read(&mut self) -> Vec<u8> {
                tokio::time::timeout(Duration::from_secs(2), self.link.rx.recv())
                    .await
                    .unwrap()
                    .unwrap()
            }

            fn forward(&self, effects: Vec<Effect>) {
                for effect in effects {
                    if let Effect::Send { path, packet } = effect
                        && path == self.id
                    {
                        self.link.tx.send(packet).unwrap();
                    }
                }
            }

            async fn prove(&mut self, engine: &mut TransportEngine, now: u64) -> AcceptOutcome {
                let msg2 = self.read().await;
                let effects = engine.on_packet(self.id, &msg2, now).unwrap();
                self.forward(effects);
                let outcome = (&mut self.accept).await.unwrap().unwrap();
                settle().await;
                outcome
            }

            async fn frame(&mut self, engine: &mut TransportEngine, now: u64) -> AppFrame {
                loop {
                    let packet = self.read().await;
                    for effect in engine.on_packet(self.id, &packet, now).unwrap() {
                        if let Effect::Frame(frame) = effect {
                            return frame;
                        }
                        self.forward(vec![effect]);
                    }
                }
            }
        }

        async fn established(
            service: &Arc<SecureService>,
            engine: &mut TransportEngine,
        ) -> (Dial, SessionHandle) {
            let id = candidate(engine, TransportPathKind::Direct);
            let mut dial = Dial::open(
                service,
                id,
                engine.prepare_upgrade_handshake(id, 0).unwrap(),
            );
            let AcceptOutcome::New(handle) = dial.prove(engine, 5).await else {
                panic!("expected New")
            };
            assert_eq!(engine.ticket(), Some(handle.ticket));
            (dial, handle)
        }

        async fn expect_request(handle: &mut SessionHandle, text: &str) {
            let frame = tokio::time::timeout(Duration::from_secs(2), handle.recv())
                .await
                .unwrap();
            assert_eq!(frame, Some(AppFrame::text(text)));
        }

        #[tokio::test(start_paused = true)]
        async fn delayed_open_before_arrival_retries_without_losing_retained_output() {
            let (service, config) = setup();
            let mut engine = TransportEngine::new(config).unwrap();
            let (mut a, mut handle) = established(&service, &mut engine).await;
            let id = candidate(&mut engine, TransportPathKind::Relay);
            let delayed = engine.prepare_upgrade_handshake(id, 6).unwrap();

            a.forward(engine.send(AppFrame::text("first"), 7).unwrap());
            expect_request(&mut handle, "first").await;
            let ack = a.read().await;
            engine.on_packet(a.id, &ack, 100).unwrap();
            engine.on_path_closed(a.id, 101);
            drop(a);
            handle.send(AppFrame::text("retained")).unwrap();
            settle().await;
            assert_eq!(service.attached_paths(), 0);

            let mut b = Dial::open(&service, id, delayed);
            let refusal = b.read().await;
            assert_eq!(
                reject_reason(&refusal),
                Some(RejectReason::PositionMismatch)
            );
            assert!(b.accept.await.unwrap().is_err());
            let effects = engine.on_packet(id, &refusal, 130).unwrap();
            assert!(!effects.iter().any(|e| matches!(e, Effect::Closed { .. })));
            {
                let sessions = service.sessions.lock().unwrap();
                let guard = lock(&sessions[&ID].session);
                assert_eq!(guard.layer.resume_state(), (2, 2));
                assert_eq!(guard.layer.oldest_unacked(), Some(1));
            }
            let mut retry = Dial::open(
                &service,
                id,
                engine.prepare_upgrade_handshake(id, 135).unwrap(),
            );
            assert!(matches!(
                retry.prove(&mut engine, 140).await,
                AcceptOutcome::Resumed { .. }
            ));
            retry.forward(engine.send(AppFrame::text("second"), 141).unwrap());
            expect_request(&mut handle, "second").await;
            assert_eq!(
                retry.frame(&mut engine, 160).await,
                AppFrame::text("retained")
            );
        }

        async fn restart(half_open: bool) {
            let (service, mut config) = setup();
            let mut old = TransportEngine::new(config.clone()).unwrap();
            let (mut a, mut handle) = established(&service, &mut old).await;
            for i in 1..=3 {
                let text = format!("old-{i}");
                a.forward(old.send(AppFrame::text(&text), 10 + i).unwrap());
                expect_request(&mut handle, &text).await;
            }
            handle.send(AppFrame::text("reply")).unwrap();
            assert_eq!(a.frame(&mut old, 40).await, AppFrame::text("reply"));
            a.forward(old.tick(400));
            let previous = half_open.then_some(a);
            settle().await;
            assert_eq!(service.attached_paths(), usize::from(half_open));

            config.resume = old.ticket();
            let mut fresh = TransportEngine::new(config).unwrap();
            let id = candidate(&mut fresh, TransportPathKind::Direct);
            let mut b = Dial::open(
                &service,
                id,
                fresh.prepare_upgrade_handshake(id, 500).unwrap(),
            );
            let msg2 = b.read().await;
            if !half_open {
                // Fill the retained window and spill into the overflow queue
                // during proof. Neither may leak into the restarted stream.
                for _ in 0..=crate::session::DEFAULT_WINDOW_RECORDS {
                    handle.send(AppFrame::text("during proof")).unwrap();
                }
                settle().await;
                let sessions = service.sessions.lock().unwrap();
                assert_eq!(
                    lock(&sessions[&ID].session).layer.unacked_records(),
                    crate::session::DEFAULT_WINDOW_RECORDS
                );
            }
            b.forward(fresh.on_packet(id, &msg2, 510).unwrap());
            settle().await;
            assert_ne!(fresh.ticket(), old.ticket());
            assert_eq!(service.attached_paths(), 1);
            if let Some(previous) = previous {
                assert!(previous.link.tx.is_closed());
            }
            for i in 1..=4 {
                let text = format!("new-{i}");
                b.forward(fresh.send(AppFrame::text(&text), 520 + i).unwrap());
                expect_request(&mut handle, &text).await;
            }
            handle.send(AppFrame::text("new reply")).unwrap();
            assert_eq!(b.frame(&mut fresh, 550).await, AppFrame::text("new reply"));

            // A previous engine attempting to rejoin must start over.
            let id = candidate(&mut old, TransportPathKind::Relay);
            let mut stale = Dial::open(
                &service,
                id,
                old.prepare_upgrade_handshake(id, 560).unwrap(),
            );
            let refusal = stale.read().await;
            assert_eq!(reject_reason(&refusal), Some(RejectReason::SessionExpired));
            assert!(old.on_packet(id, &refusal, 570).unwrap().iter().any(
                |e| matches!(e, Effect::Closed { reason } if reason == SESSION_EXPIRED_REASON)
            ));
        }

        #[tokio::test(start_paused = true)]
        async fn a_restarted_engine_never_gets_a_download_parked_for_the_last_one() {
            let (service, mut config) = setup();
            let mut old = TransportEngine::new(config.clone()).unwrap();
            let (a, handle) = established(&service, &mut old).await;
            let (sender, mut frames) = handle.into_parts();
            a.forward(old.send(AppFrame::text("old hello"), 10).unwrap());
            let queued = frames.recv().await.unwrap();
            let (call, _) = park_download(&sender).await;

            config.resume = old.ticket();
            let mut fresh = TransportEngine::new(config).unwrap();
            let id = candidate(&mut fresh, TransportPathKind::Direct);
            let mut b = Dial::open(
                &service,
                id,
                fresh.prepare_upgrade_handshake(id, 500).unwrap(),
            );
            assert!(matches!(
                b.prove(&mut fresh, 510).await,
                AcceptOutcome::Resumed { .. }
            ));
            drop(a);
            assert!(call.is_finished());
            assert!(matches!(call.await.unwrap(), Err(SecureError::Replaced)));

            // A reader between two chunks at takeover is stale too, even
            // once a new hello has renewed the connection's sender.
            let mut renewed = sender.clone();
            assert_eq!(queued, AppFrame::text("old hello"));
            assert!(!renewed.refresh_engine(0));
            assert!(matches!(renewed.check_engine(), Err(SecureError::Replaced)));
            assert!(matches!(
                renewed.send_reply("old metadata".into(), false),
                Err(SecureError::Replaced)
            ));
            b.forward(fresh.send(AppFrame::text("hello"), 520).unwrap());
            assert_eq!(frames.recv().await, Some(AppFrame::text("hello")));
            assert!(renewed.refresh_engine(1));
            assert!(!renewed.refresh_engine(2));
            assert!(matches!(
                sender.send_download(AppFrame::binary(vec![1u8])).await,
                Err(SecureError::Replaced)
            ));
            // The session goes on, and the new engine's first frame is its own.
            let own = AppFrame::binary(vec![9u8; 1024]);
            renewed.send_download(own.clone()).await.unwrap();
            assert_eq!(b.frame(&mut fresh, 550).await, own);
        }

        #[tokio::test(start_paused = true)]
        async fn a_path_switch_admits_a_waiting_download_and_keeps_its_reader() {
            let (service, config) = setup();
            let mut engine = TransportEngine::new(config).unwrap();
            let (mut a, handle) = established(&service, &mut engine).await;
            let (mut sender, _frames) = handle.into_parts();
            let (call, admitted) = park_download(&sender).await;

            // The client takes every chunk, but no acknowledgement gets out
            // before the path is lost.
            let mut taken = 0;
            while taken < admitted {
                let packet = a.read().await;
                let effects = engine.on_packet(a.id, &packet, 20).unwrap();
                taken += effects
                    .iter()
                    .filter(|effect| matches!(effect, Effect::Frame(_)))
                    .count();
            }
            engine.on_path_closed(a.id, 30);
            drop(a);
            settle().await;
            assert_eq!(service.attached_paths(), 0);
            assert!(!call.is_finished());

            // The position the same engine resumes with makes the room.
            let id = candidate(&mut engine, TransportPathKind::Relay);
            let mut b = Dial::open(
                &service,
                id,
                engine.prepare_upgrade_handshake(id, 40).unwrap(),
            );
            assert!(matches!(
                b.prove(&mut engine, 50).await,
                AcceptOutcome::Resumed { .. }
            ));
            assert!(call.is_finished());
            call.await.unwrap().unwrap();
            assert_eq!(
                b.frame(&mut engine, 60).await,
                AppFrame::binary(vec![7u8; 64 * 1024])
            );
            assert!(sender.check_engine().is_ok());
            assert!(!sender.refresh_engine(0));
        }

        #[tokio::test(start_paused = true)]
        async fn restart_with_half_open_old_path() {
            restart(true).await;
        }

        #[tokio::test(start_paused = true)]
        async fn restart_while_daemon_streams() {
            restart(false).await;
        }

        /// Open until the server has replied, but leave the proof unsent.
        async fn hold_first_flight(
            service: &Arc<SecureService>,
            mut config: EngineConfig,
            id: u8,
        ) -> Dial {
            config.session_id = [id; SESSION_ID_LEN];
            let mut engine = TransportEngine::new(config).unwrap();
            let path = candidate(&mut engine, TransportPathKind::Direct);
            let mut dial = Dial::open(
                service,
                path,
                engine.prepare_upgrade_handshake(path, 0).unwrap(),
            );
            let _reply = dial.read().await;
            dial
        }

        #[tokio::test(start_paused = true)]
        async fn a_proven_open_displaces_only_the_oldest_unproved_ticketless_reservation() {
            let (service, config) = setup();
            let cap = service.options().max_detached_per_device;
            let mut parked = Vec::new();
            for i in 0..cap {
                parked.push(hold_first_flight(&service, config.clone(), i as u8).await);
            }
            let mut engine = TransportEngine::new(config).unwrap();
            let path = candidate(&mut engine, TransportPathKind::Direct);
            let mut real = Dial::open(
                &service,
                path,
                engine.prepare_upgrade_handshake(path, 0).unwrap(),
            );
            let reply = real.read().await;
            let open = engine.on_packet(path, &reply, 1).unwrap();
            assert!(engine.ticket().is_none(), "must prove the channel first");
            assert_eq!(service.pending.lock().unwrap().len(), cap);
            real.forward(open);
            let AcceptOutcome::New(handle) = (&mut real.accept).await.unwrap().unwrap() else {
                panic!("the proven dial should get a place");
            };
            let welcome = real.read().await;
            engine.on_packet(path, &welcome, 2).unwrap();
            assert_eq!(engine.ticket(), Some(handle.ticket));
            let pending = service.pending.lock().unwrap();
            assert_eq!(pending.len(), cap - 1);
            assert!(!pending.contains_key(&[0; SESSION_ID_LEN]));
            assert!(pending.contains_key(&[1; SESSION_ID_LEN]));
        }

        #[tokio::test(start_paused = true)]
        async fn repeated_first_packets_cannot_displace_a_real_dial_waiting_for_proof() {
            let (service, config) = setup();
            let mut engine = TransportEngine::new(config.clone()).unwrap();
            let path = candidate(&mut engine, TransportPathKind::Direct);
            let mut real = Dial::open(
                &service,
                path,
                engine.prepare_upgrade_handshake(path, 0).unwrap(),
            );
            let reply = real.read().await;
            let mut parked = Vec::new();
            for i in 1..service.options().max_detached_per_device {
                parked.push(hold_first_flight(&service, config.clone(), i as u8).await);
            }
            let mut other = config;
            other.session_id = [33; SESSION_ID_LEN];
            let mut other = TransportEngine::new(other).unwrap();
            let id = candidate(&mut other, TransportPathKind::Direct);
            let first = other.prepare_upgrade_handshake(id, 0).unwrap();
            for _ in 0..2 {
                let mut dial = Dial::open(&service, id, first.clone());
                let _reply = dial.read().await;
                parked.push(dial);
                assert!(service.pending.lock().unwrap().contains_key(&ID));
            }
            assert_eq!(service.session_count(), 0);
            real.forward(engine.on_packet(path, &reply, 1).unwrap());
            assert!(matches!(
                real.accept.await.unwrap().unwrap(),
                AcceptOutcome::New(_)
            ));
        }

        #[tokio::test(start_paused = true)]
        async fn simultaneous_first_paths_share_a_ticket_in_either_proof_order() {
            for reverse in [false, true] {
                let (service, config) = setup();
                let mut engine = TransportEngine::new(config).unwrap();
                let a = candidate(&mut engine, TransportPathKind::Direct);
                let b = candidate(&mut engine, TransportPathKind::Relay);
                let c = candidate(&mut engine, TransportPathKind::Tailscale);
                let mut first =
                    Dial::open(&service, a, engine.prepare_upgrade_handshake(a, 0).unwrap());
                let mut second =
                    Dial::open(&service, b, engine.prepare_upgrade_handshake(b, 0).unwrap());
                let late = engine.prepare_upgrade_handshake(c, 0).unwrap();
                settle().await;
                assert_eq!(service.pending.lock().unwrap()[&ID].waiters, 2);
                assert_eq!(service.session_count(), 0);
                engine.send(AppFrame::text("queued"), 1).unwrap();
                if reverse {
                    std::mem::swap(&mut first, &mut second);
                }
                let AcceptOutcome::New(mut handle) = first.prove(&mut engine, 10).await else {
                    panic!("first proof wins")
                };
                assert!(matches!(
                    second.prove(&mut engine, 11).await,
                    AcceptOutcome::Resumed { .. }
                ));
                assert_eq!(engine.ticket(), Some(handle.ticket));
                expect_request(&mut handle, "queued").await;

                // Lose the first transmission. The third path's ticketless
                // Open loses the race, then redials with the winning ticket.
                let _ = engine.send(AppFrame::text("pending"), 12).unwrap();
                let mut loser = Dial::open(&service, c, late);
                let refusal = loser.read().await;
                assert_eq!(reject_reason(&refusal), Some(RejectReason::BadHandshake));
                let effects = engine.on_packet(c, &refusal, 13).unwrap();
                assert!(!effects.iter().any(|e| matches!(e, Effect::Closed { .. })));
                // The socket carrying the pending write is gone, so
                // retransmission must use the new channel's nonce space.
                engine.on_path_closed(a, 14);
                engine.on_path_closed(b, 14);
                drop((first, second));
                let mut retry = Dial::open(
                    &service,
                    c,
                    engine.prepare_upgrade_handshake(c, 15).unwrap(),
                );
                assert!(matches!(
                    retry.prove(&mut engine, 16).await,
                    AcceptOutcome::Resumed { .. }
                ));
                assert_eq!(engine.ticket(), Some(handle.ticket));
                expect_request(&mut handle, "pending").await;
                assert_eq!(service.session_count(), 1);
            }
        }

        #[tokio::test(start_paused = true)]
        async fn ticketed_redial_can_prove_a_pending_first_connection() {
            let (service, config) = setup();
            let mut engine = TransportEngine::new(config).unwrap();
            let a = candidate(&mut engine, TransportPathKind::Direct);
            let b = candidate(&mut engine, TransportPathKind::Relay);
            let mut first =
                Dial::open(&service, a, engine.prepare_upgrade_handshake(a, 0).unwrap());
            let welcome = first.read().await;
            let _proof_in_flight = engine.on_packet(a, &welcome, 1).unwrap();
            engine.on_path_closed(a, 2);
            engine.send(AppFrame::text("pending"), 3).unwrap();
            let mut retry =
                Dial::open(&service, b, engine.prepare_upgrade_handshake(b, 4).unwrap());
            let AcceptOutcome::New(mut handle) = retry.prove(&mut engine, 5).await else {
                panic!("first proof owns the session")
            };
            assert_eq!(engine.ticket(), Some(handle.ticket));
            expect_request(&mut handle, "pending").await;
            drop(first);
        }

        #[tokio::test(start_paused = true)]
        async fn concurrent_fresh_proofs_reset_only_once() {
            let (service, mut config) = setup();
            let mut old = TransportEngine::new(config.clone()).unwrap();
            let (_previous, mut handle) = established(&service, &mut old).await;
            config.resume = old.ticket();
            let mut fresh = TransportEngine::new(config).unwrap();
            let a = candidate(&mut fresh, TransportPathKind::Direct);
            let b = candidate(&mut fresh, TransportPathKind::Relay);
            let mut first = Dial::open(&service, a, fresh.prepare_upgrade_handshake(a, 0).unwrap());
            let mut second =
                Dial::open(&service, b, fresh.prepare_upgrade_handshake(b, 0).unwrap());
            let msg2 = second.read().await;
            first.prove(&mut fresh, 10).await;
            first.forward(fresh.send(AppFrame::text("first"), 11).unwrap());
            expect_request(&mut handle, "first").await;
            // Welcome also flushes any unacknowledged data on the active
            // path. Deliver every ciphertext in order on its own channel.
            for effect in fresh.on_packet(b, &msg2, 15).unwrap() {
                if let Effect::Send { path, packet } = effect {
                    let target = if path == a { &first } else { &second };
                    target.link.tx.send(packet).unwrap();
                }
            }
            settle().await;
            assert_eq!(service.attached_paths(), 2);
            first.forward(fresh.send(AppFrame::text("second"), 20).unwrap());
            expect_request(&mut handle, "second").await;
        }

        /// One path of a 2.7.0 client: the handshake is answered, and its
        /// `Open` goes out when the test says so.
        struct LegacyPath {
            link: MemLink,
            channel: SecureChannel,
            accept: tokio::task::JoinHandle<Result<AcceptOutcome, SecureError>>,
        }

        impl LegacyPath {
            async fn dial(service: &Arc<SecureService>, device: &DeviceIdentity) -> Self {
                let (mut link, server) = mem_pair();
                let accept = tokio::spawn({
                    let service = Arc::clone(service);
                    async move { service.accept(Box::new(server)).await }
                });
                let channel = client_handshake(&mut link, service, device, ID, None).await;
                Self {
                    link,
                    channel,
                    accept,
                }
            }

            /// Sends the `Open`; returns the outcome and the daemon's first
            /// packet, `None` when it only closed the socket.
            async fn open(
                &mut self,
                token: Option<[u8; TOKEN_LEN]>,
                recv_next: u64,
                send_next: u64,
            ) -> (Result<AcceptOutcome, SecureError>, Option<Vec<u8>>) {
                let open = Control::Open {
                    token,
                    recv_next,
                    send_next,
                    mode: OpenMode::Legacy,
                };
                let record = Record::control(&open).encode_plaintext().unwrap();
                let packet = Packet {
                    kind: PacketKind::Record,
                    session_id: ID,
                    body: self.channel.seal(&record).unwrap(),
                }
                .encode();
                self.link.send_packet(packet).await.unwrap();
                let answer = self.link.recv_packet().await.unwrap();
                ((&mut self.accept).await.unwrap(), answer)
            }

            async fn data(&mut self, seq: u64) {
                client_data(&mut self.link, &mut self.channel, ID, seq, false).await;
            }
        }

        async fn legacy_session(
            service: &Arc<SecureService>,
            device: &DeviceIdentity,
        ) -> (LegacyPath, SessionHandle, [u8; TOKEN_LEN]) {
            let mut path = LegacyPath::dial(service, device).await;
            let (outcome, welcome) = path.open(None, 1, 1).await;
            let Ok(AcceptOutcome::New(handle)) = outcome else {
                panic!("expected New")
            };
            let token = welcome_token(&mut path.channel, &welcome.unwrap());
            (path, handle, token)
        }

        async fn expect_end(service: &SecureService, handle: &mut SessionHandle) {
            let ended = tokio::time::timeout(Duration::from_secs(2), handle.recv()).await;
            assert_eq!(ended.expect("the old application loop ends"), None);
            assert_eq!(service.session_count(), 0);
            assert!(handle.send(AppFrame::text("late reply")).is_err());
        }

        #[tokio::test(start_paused = true)]
        async fn a_restarted_legacy_client_gets_a_session_of_its_own() {
            for half_open in [false, true] {
                let (service, config) = setup();
                let device = &config.identity;
                let (mut old, mut handle, token) = legacy_session(&service, device).await;
                for seq in 1..=3 {
                    old.data(seq).await;
                    expect_request(&mut handle, &format!("frame {seq}")).await;
                }
                let mut previous = Some(old);
                if !half_open {
                    previous = None;
                    settle().await;
                    assert_eq!(service.attached_paths(), 0);
                }

                let mut restarted = LegacyPath::dial(&service, device).await;
                let (outcome, answer) = restarted.open(Some(token), 1, 1).await;
                assert!(matches!(outcome, Err(SecureError::NotPaired)));
                assert_eq!(
                    reject_reason(&answer.unwrap()),
                    Some(RejectReason::SessionExpired)
                );

                if let Some(mut old) = previous {
                    // It may be another window: it keeps its replies and its
                    // place until its own path goes.
                    handle.send(AppFrame::text("reply")).unwrap();
                    let reply = daemon_frame(&mut old.link, &mut old.channel, &mut 0).await;
                    assert_eq!(joined(&reply), b"reply");
                    drop(old);
                }
                expect_end(&service, &mut handle).await;

                let (_link, _channel, outcome, _) =
                    attach(&service, device, [91; SESSION_ID_LEN], None).await;
                assert!(matches!(outcome, Ok(AcceptOutcome::New(_))));
            }
        }

        #[tokio::test(start_paused = true)]
        async fn a_delayed_legacy_open_neither_rewinds_nor_repeats_a_request() {
            let (service, config) = setup();
            let device = &config.identity;
            let (mut a, mut handle, token) = legacy_session(&service, device).await;
            a.data(1).await;
            expect_request(&mut handle, "frame 1").await;
            let mut b = LegacyPath::dial(&service, device).await;
            // The first path moves on while the second one's Open travels.
            a.data(2).await;
            expect_request(&mut handle, "frame 2").await;
            let (outcome, welcome) = b.open(Some(token), 1, 2).await;
            assert!(matches!(outcome, Ok(AcceptOutcome::Resumed { .. })));
            let packet = Packet::decode(&welcome.unwrap()).unwrap();
            let plain = b.channel.open(&packet.body).unwrap();
            let record = Record::decode_plaintext(&plain).unwrap();
            assert!(matches!(
                Control::decode(&record.payload),
                Ok(Control::Welcome { recv_next: 3, .. })
            ));
            b.data(2).await;
            b.data(3).await;
            expect_request(&mut handle, "frame 3").await;
        }

        #[tokio::test(start_paused = true)]
        async fn an_unclear_legacy_open_closes_only_its_own_path() {
            let (service, config) = setup();
            let device = &config.identity;
            let (mut a, mut handle, token) = legacy_session(&service, device).await;
            let mut b = LegacyPath::dial(&service, device).await;
            a.data(1).await;
            expect_request(&mut handle, "frame 1").await;
            let (outcome, answer) = b.open(Some(token), 1, 1).await;
            assert!(matches!(outcome, Err(SecureError::Protocol(_))));
            // A reject would end the client's session on every path.
            assert!(answer.is_none());
            a.data(2).await;
            expect_request(&mut handle, "frame 2").await;

            let mut again = LegacyPath::dial(&service, device).await;
            let (outcome, _) = again.open(Some(token), 1, 3).await;
            assert!(matches!(outcome, Ok(AcceptOutcome::Resumed { .. })));
            again.data(3).await;
            expect_request(&mut handle, "frame 3").await;
        }

        #[tokio::test(start_paused = true)]
        async fn a_ticketless_legacy_sibling_that_lost_the_race_is_not_rejected() {
            let (service, config) = setup();
            let device = &config.identity;
            let mut late = LegacyPath::dial(&service, device).await;
            let (_a, _handle, token) = legacy_session(&service, device).await;
            let (outcome, answer) = late.open(None, 1, 1).await;
            assert!(outcome.is_err());
            assert!(answer.is_none());
            let mut again = LegacyPath::dial(&service, device).await;
            let (outcome, _) = again.open(Some(token), 1, 1).await;
            assert!(matches!(outcome, Ok(AcceptOutcome::Resumed { .. })));
        }

        #[tokio::test(start_paused = true)]
        async fn a_legacy_client_never_joins_an_identified_engines_session() {
            let (service, config) = setup();
            let mut engine = TransportEngine::new(config.clone()).unwrap();
            let (mut a, mut handle) = established(&service, &mut engine).await;
            let mut older = LegacyPath::dial(&service, &config.identity).await;
            let (outcome, answer) = older.open(Some(handle.ticket.token), 1, 1).await;
            assert!(outcome.is_err());
            assert_eq!(
                reject_reason(&answer.unwrap()),
                Some(RejectReason::SessionExpired)
            );
            a.forward(engine.send(AppFrame::text("still here"), 20).unwrap());
            expect_request(&mut handle, "still here").await;
            handle.send(AppFrame::text("reply")).unwrap();
            assert_eq!(a.frame(&mut engine, 30).await, AppFrame::text("reply"));
        }
    }

    /// About 64 KiB of transcript-shaped JSON: compressible like a thread page.
    fn bulk_text() -> String {
        let mut out =
            String::from(r#"{"kind":"response","id":7,"result":{"ok":{"type":"thread","events":["#);
        let mut seq = 0u64;
        while out.len() < 64 * 1024 {
            out.push_str(&format!(
                r#"{{"seq":{seq},"event":{{"type":"item_completed","thread_id":"thr_01JX","item":{{"kind":"message","text":"step {seq}: read the file and ran the tests"}}}}}},"#
            ));
            seq += 1;
        }
        out.push_str("]}}}");
        out
    }

    /// Sends one single-fragment data record from a hand-made client.
    async fn client_data(
        client: &mut MemLink,
        channel: &mut SecureChannel,
        session: SessionId,
        seq: u64,
        inflates: bool,
    ) {
        let mut record = Record::data(false, format!("frame {seq}").into_bytes());
        record.seq = seq;
        record.msg_id = seq;
        record.inflates = inflates;
        client
            .send_packet(
                Packet {
                    kind: PacketKind::Record,
                    session_id: session,
                    body: channel.seal(&record.encode_plaintext().unwrap()).unwrap(),
                }
                .encode(),
            )
            .await
            .unwrap();
    }

    /// Reads the daemon's data records until one application frame is whole.
    /// `after` is the highest sequence already read: retransmits of earlier
    /// records (this client never acks) are skipped.
    async fn daemon_frame(
        client: &mut MemLink,
        channel: &mut SecureChannel,
        after: &mut u64,
    ) -> Vec<Record> {
        let mut records: Vec<Record> = Vec::new();
        loop {
            let packet = tokio::time::timeout(Duration::from_secs(10), client.recv_packet())
                .await
                .expect("a record in time")
                .unwrap()
                .expect("link open");
            let packet = Packet::decode(&packet).unwrap();
            let record = Record::decode_plaintext(&channel.open(&packet.body).unwrap()).unwrap();
            if record.kind != RecordKind::Data || record.seq <= *after {
                continue;
            }
            *after = record.seq;
            let last = record.frag_last;
            records.push(record);
            if last {
                return records;
            }
        }
    }

    fn joined(records: &[Record]) -> Vec<u8> {
        records
            .iter()
            .flat_map(|record| record.payload.clone())
            .collect()
    }

    /// Opens a session the way an engine of either age does over two round
    /// trips: `inflates` is the capability byte its `Open` record carries
    /// (zero from an engine older than ADR-211).
    async fn attach_as(
        service: &Arc<SecureService>,
        device: &DeviceIdentity,
        session: SessionId,
        token: Option<[u8; TOKEN_LEN]>,
        recv_next: u64,
        inflates: bool,
    ) -> (
        MemLink,
        SecureChannel,
        Result<AcceptOutcome, SecureError>,
        Option<Vec<u8>>,
    ) {
        let (mut client, server) = mem_pair();
        let task = tokio::spawn({
            let service = Arc::clone(service);
            async move { service.accept(Box::new(server)).await }
        });
        let mut channel = client_handshake(&mut client, service, device, session, None).await;
        let mut record = Record::control(&Control::Open {
            token,
            recv_next,
            send_next: 1,
            mode: OpenMode::Legacy,
        });
        record.inflates = inflates;
        let open = Packet {
            kind: PacketKind::Record,
            session_id: session,
            body: channel.seal(&record.encode_plaintext().unwrap()).unwrap(),
        }
        .encode();
        client.send_packet(open).await.unwrap();
        let answer = client.recv_packet().await.unwrap();
        let outcome = task.await.unwrap();
        (client, channel, outcome, answer)
    }

    #[tokio::test]
    async fn a_bulk_frame_is_compressed_only_for_an_engine_that_inflates_when_it_attached() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let bulk = bulk_text();

        // An older engine's Open leaves the capability byte zero: bulk goes
        // out as it is.
        let session = [83u8; SESSION_ID_LEN];
        let (mut client, mut channel, outcome, welcome) =
            attach_as(&service, &device, session, None, 0, false).await;
        welcome_token(&mut channel, &welcome.unwrap());
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("new session");
        };
        let (sender, mut frames) = handle.into_parts();
        let mut after = 0;
        assert!(!sender.peer_inflates());
        // The attach decides: a later record cannot switch it on.
        client_data(&mut client, &mut channel, session, 1, true).await;
        frames.recv().await.expect("frame 1");
        assert!(!sender.peer_inflates());
        sender.send_bulk(AppFrame::text(bulk.clone())).unwrap();
        let plain = daemon_frame(&mut client, &mut channel, &mut after).await;
        assert!(plain.iter().all(|record| !record.compressed));
        assert_eq!(joined(&plain), bulk.as_bytes());

        // A frame compressed while a current engine was attached, which
        // enters the window only after an older one took over, goes out
        // inflated again.
        let packed = crate::compress::deflate_frame(AppFrame::text(bulk.clone()));
        assert!(packed.compressed);
        sender.send(packed).unwrap();
        let again = daemon_frame(&mut client, &mut channel, &mut after).await;
        assert!(again.iter().all(|record| !record.compressed));
        assert_eq!(joined(&again), bulk.as_bytes());

        // A current engine's Open says it inflates: the same frame is
        // deflated before sealing.
        let session = [85u8; SESSION_ID_LEN];
        let (mut client, mut channel, outcome, welcome) =
            attach_as(&service, &device, session, None, 0, true).await;
        welcome_token(&mut channel, &welcome.unwrap());
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("new session");
        };
        let (sender, _frames) = handle.into_parts();
        let mut after = 0;
        assert!(sender.peer_inflates());
        sender.send_bulk(AppFrame::text(bulk.clone())).unwrap();
        let packed = daemon_frame(&mut client, &mut channel, &mut after).await;
        assert!(packed.iter().all(|record| record.compressed));
        let wire = joined(&packed);
        assert!(
            wire.len() * 4 < bulk.len(),
            "{} of {}",
            wire.len(),
            bulk.len()
        );
        assert_eq!(crate::compress::inflate(&wire).unwrap(), bulk.as_bytes());

        // A frame not sent as bulk (a live event) is never compressed.
        sender.send(AppFrame::text(bulk.clone())).unwrap();
        let live = daemon_frame(&mut client, &mut channel, &mut after).await;
        assert!(live.iter().all(|record| !record.compressed));
    }

    /// What the session has not had acknowledged yet, in records.
    fn unacked(service: &SecureService, session: SessionId) -> usize {
        let sessions = service.sessions.lock().unwrap();
        lock(&sessions[&session].session).layer.unacked_records()
    }

    /// Sends 64 KiB download frames until one has to wait, and returns that
    /// waiting call and how many were admitted before it.
    async fn park_download(
        sender: &SessionSender,
    ) -> (tokio::task::JoinHandle<Result<(), SecureError>>, usize) {
        for admitted in 0..crate::session::DOWNLOAD_WINDOW_RECORDS {
            let call = tokio::spawn({
                let sender = sender.clone();
                async move {
                    sender
                        .send_download(AppFrame::binary(vec![7u8; 64 * 1024]))
                        .await
                }
            });
            settle().await;
            if !call.is_finished() {
                return (call, admitted);
            }
            call.await.unwrap().unwrap();
        }
        panic!("no download ever waited");
    }

    #[tokio::test(start_paused = true)]
    async fn a_download_waits_for_acknowledgements_while_replies_go_ahead() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [91u8; SESSION_ID_LEN];
        let (mut client, mut channel, outcome, welcome) =
            attach(&service, &device, session, None).await;
        welcome_token(&mut channel, &welcome.unwrap());
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("new session");
        };
        let (sender, _frames) = handle.into_parts();

        sender.send(AppFrame::text("announce")).unwrap();
        let (call, admitted) = park_download(&sender).await;
        assert_eq!(
            admitted,
            crate::session::DOWNLOAD_WINDOW_BYTES / (64 * 1024) - 1,
            "the announcement leaves no room for the last one"
        );
        // A reply enters the window at once, past the waiting frame.
        let before = unacked(&service, session);
        sender.send(AppFrame::text("reply")).unwrap();
        settle().await;
        assert_eq!(unacked(&service, session), before + 1);
        assert!(!call.is_finished());

        let mut after = 0;
        let first = daemon_frame(&mut client, &mut channel, &mut after).await;
        assert_eq!(joined(&first), b"announce");
        for _ in 0..admitted {
            let chunk = daemon_frame(&mut client, &mut channel, &mut after).await;
            assert_eq!(joined(&chunk).len(), 64 * 1024);
        }
        let reply = daemon_frame(&mut client, &mut channel, &mut after).await;
        assert_eq!(joined(&reply), b"reply");

        let ack = Record::ack(after, 0);
        client
            .send_packet(
                Packet {
                    kind: PacketKind::Record,
                    session_id: session,
                    body: channel.seal(&ack.encode_plaintext().unwrap()).unwrap(),
                }
                .encode(),
            )
            .await
            .unwrap();
        settle().await;
        assert!(call.is_finished(), "the acknowledgement admits the frame");
        call.await.unwrap().unwrap();
        let chunk = daemon_frame(&mut client, &mut channel, &mut after).await;
        assert_eq!(joined(&chunk), vec![7u8; 64 * 1024]);
    }

    #[tokio::test(start_paused = true)]
    async fn a_dropped_download_leaves_its_place_and_closing_ends_the_wait() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [92u8; SESSION_ID_LEN];
        let (client, _channel, outcome, _welcome) = attach(&service, &device, session, None).await;
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("new session");
        };
        let (sender, _frames) = handle.into_parts();
        drop(client);
        settle().await;

        let (dropped, _) = park_download(&sender).await;
        dropped.abort();
        settle().await;
        let (call, admitted) = park_download(&sender).await;
        assert_eq!(admitted, 0, "nothing was acknowledged");
        assert!(!sender.closed.load(Ordering::SeqCst));

        sender.close();
        settle().await;
        assert!(call.is_finished());
        assert!(matches!(call.await.unwrap(), Err(SecureError::Closed)));
        assert!(matches!(
            sender.send_download(AppFrame::binary(vec![7u8])).await,
            Err(SecureError::Closed)
        ));
    }

    #[tokio::test(start_paused = true)]
    async fn a_download_waiting_on_an_absent_client_ends_with_the_resume_grace() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [93u8; SESSION_ID_LEN];
        let (client, _channel, outcome, _welcome) = attach(&service, &device, session, None).await;
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("new session");
        };
        let (sender, _frames) = handle.into_parts();
        drop(client);
        settle().await;
        let (call, _) = park_download(&sender).await;
        let grace = service.options().resume_grace;
        let outcome = tokio::time::timeout(grace + Duration::from_secs(1), call)
            .await
            .expect("the wait is bounded");
        assert!(matches!(outcome.unwrap(), Err(SecureError::Closed)));
    }

    #[tokio::test]
    async fn a_download_frame_that_cannot_be_sent_is_refused_without_ending_the_session() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let (_client, _channel, outcome, _welcome) =
            attach(&service, &device, [94u8; SESSION_ID_LEN], None).await;
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("new session");
        };
        let (sender, _frames) = handle.into_parts();
        let huge = AppFrame::binary(vec![0u8; DEFAULT_MAX_FRAME_BYTES + 1]);
        assert!(matches!(
            sender.send_download(huge).await,
            Err(SecureError::Session(SessionError::FrameTooLarge { .. }))
        ));
        let packed = crate::compress::deflate_frame(AppFrame::text(bulk_text()));
        assert!(packed.compressed);
        assert!(matches!(
            sender.send_download(packed).await,
            Err(SecureError::Protocol(_))
        ));
        sender
            .send_download(AppFrame::binary(vec![1u8]))
            .await
            .unwrap();
    }

    /// A current engine with an established session on `service`: the
    /// engine, its path, the client end of its link and the daemon's side.
    async fn engine_session(
        service: &Arc<SecureService>,
        device: &DeviceIdentity,
        session: SessionId,
    ) -> (
        crate::engine::TransportEngine,
        PathId,
        MemLink,
        SessionSender,
        mpsc::Receiver<AppFrame>,
    ) {
        use crate::engine::{EngineConfig, PathSpec, TransportEngine};
        use rein_protocol::TransportPathKind;

        let (mut client_link, server_link) = mem_pair();
        let accept = tokio::spawn({
            let service = Arc::clone(service);
            async move { service.accept(Box::new(server_link)).await }
        });
        let mut engine = TransportEngine::new(EngineConfig::new(
            session,
            device.clone(),
            service.public_identity().noise_public,
        ))
        .unwrap();
        let path = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        for packet in sends(engine.on_path_open(path, 10).unwrap()) {
            client_link.send_packet(packet).await.unwrap();
        }
        let msg2 = client_link.recv_packet().await.unwrap().expect("msg2");
        for packet in sends(engine.on_packet(path, &msg2, 20).unwrap()) {
            client_link.send_packet(packet).await.unwrap();
        }
        let Ok(AcceptOutcome::New(handle)) = accept.await.unwrap() else {
            panic!("expected new session");
        };
        let (sender, mut frames) = handle.into_parts();
        for packet in sends(engine.send(AppFrame::text("hello"), 30).unwrap()) {
            client_link.send_packet(packet).await.unwrap();
        }
        assert_eq!(frames.recv().await, Some(AppFrame::text("hello")));
        (engine, path, client_link, sender, frames)
    }

    fn sends(effects: Vec<crate::engine::Effect>) -> Vec<Vec<u8>> {
        effects
            .into_iter()
            .filter_map(|effect| match effect {
                crate::engine::Effect::Send { packet, .. } => Some(packet),
                _ => None,
            })
            .collect()
    }

    #[tokio::test]
    async fn an_engine_receives_a_bulk_frame_inflated_in_fewer_bytes() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [84u8; SESSION_ID_LEN];
        let (mut engine, path, mut client_link, sender, _frames) =
            engine_session(&service, &device, session).await;
        assert!(
            sender.peer_inflates(),
            "the proof of a current engine says it inflates"
        );

        let bulk = bulk_text();
        sender.send_bulk(AppFrame::text(bulk.clone())).unwrap();
        let mut wire = 0;
        let frame = loop {
            let packet = tokio::time::timeout(Duration::from_secs(10), client_link.recv_packet())
                .await
                .expect("a packet in time")
                .unwrap()
                .expect("link open");
            wire += packet.len();
            let delivered = engine
                .on_packet(path, &packet, 40)
                .unwrap()
                .into_iter()
                .find_map(|effect| match effect {
                    crate::engine::Effect::Frame(frame) => Some(frame),
                    _ => None,
                });
            if let Some(frame) = delivered {
                break frame;
            }
        };
        assert_eq!(frame, AppFrame::text(bulk.clone()));
        assert!(
            wire * 4 < bulk.len(),
            "{wire} bytes on the wire for {}",
            bulk.len()
        );
    }

    #[tokio::test]
    async fn an_older_engine_restoring_a_ticket_with_compressed_frames_in_flight_starts_fresh() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [86u8; SESSION_ID_LEN];
        // A current engine asks for a thread page and the daemon sends it
        // compressed. The app is rolled back before anything is acknowledged.
        let (engine, _path, _client_link, sender, _frames) =
            engine_session(&service, &device, session).await;
        assert!(sender.peer_inflates());
        sender.send_bulk(AppFrame::text(bulk_text())).unwrap();
        tokio::time::timeout(Duration::from_secs(10), async {
            loop {
                let in_window =
                    service
                        .sessions
                        .lock()
                        .unwrap()
                        .get(&session)
                        .is_some_and(|endpoint| {
                            lock(&endpoint.session).would_replay_compressed(1, OpenMode::Legacy)
                        });
                if in_window {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(5)).await;
            }
        })
        .await
        .expect("the page is in the window");
        let ticket = engine.ticket().expect("a ticket");

        // The older engine restores the saved ticket and resumes from its
        // first position, as 2.7 does. Resending the window would hand it
        // deflate bytes it reads as JSON: the resume is refused instead.
        let (_old, _channel, outcome, answer) =
            attach_as(&service, &device, session, Some(ticket.token), 1, false).await;
        assert_eq!(
            reject_reason(&answer.expect("an answer")),
            Some(RejectReason::SessionExpired)
        );
        assert!(
            matches!(outcome, Err(SecureError::NotPaired)),
            "{:?}",
            outcome.err()
        );

        // The session ends, so the client starts a fresh one.
        tokio::time::timeout(Duration::from_secs(10), async {
            while service.session_count() != 0 {
                tokio::time::sleep(Duration::from_millis(10)).await;
            }
        })
        .await
        .expect("the session ended");
        let (_fresh, _channel, outcome, _answer) =
            attach_as(&service, &device, [87u8; SESSION_ID_LEN], None, 0, false).await;
        assert!(matches!(outcome, Ok(AcceptOutcome::New(_))));
    }

    #[tokio::test]
    async fn an_older_engine_resuming_past_every_compressed_frame_gets_plain_frames_after() {
        let device = DeviceIdentity::generate().unwrap();
        let service = allowed_service(&device);
        let session = [88u8; SESSION_ID_LEN];
        let (mut first, mut channel, outcome, welcome) =
            attach_as(&service, &device, session, None, 0, true).await;
        let token = welcome_token(&mut channel, &welcome.unwrap());
        let Ok(AcceptOutcome::New(handle)) = outcome else {
            panic!("new session");
        };
        let (sender, _frames) = handle.into_parts();
        let bulk = bulk_text();
        let mut after = 0;
        sender.send_bulk(AppFrame::text(bulk.clone())).unwrap();
        let packed = daemon_frame(&mut first, &mut channel, &mut after).await;
        assert!(packed.iter().all(|record| record.compressed));

        // The older engine already holds everything up to `after`: nothing
        // compressed would be sent again, so its resume is accepted, and
        // from then on bulk goes out as it is.
        let (mut old, mut old_channel, outcome, answer) =
            attach_as(&service, &device, session, Some(token), after + 1, false).await;
        assert!(
            matches!(outcome, Ok(AcceptOutcome::Resumed { .. })),
            "{:?}",
            outcome.as_ref().err()
        );
        welcome_token(&mut old_channel, &answer.unwrap());
        assert!(!sender.peer_inflates());
        sender.send_bulk(AppFrame::text(bulk.clone())).unwrap();
        let plain = daemon_frame(&mut old, &mut old_channel, &mut after).await;
        assert!(plain.iter().all(|record| !record.compressed));
        assert_eq!(joined(&plain), bulk.as_bytes());
    }
}
