//! The client-side multipath engine.
//!
//! The engine is a synchronous state machine driven by socket events and a
//! caller-supplied monotonic clock. It owns one [`SessionLayer`] and one Noise
//! handshake/channel per path. Native async code
//! ([`crate::client`]) and the wasm wrapper are thin adapters over this type;
//! tests drive it with an in-memory peer and a virtual clock.
//!
//! Path policy (ADR-009):
//!
//! - every candidate is probed in parallel with a Noise handshake;
//! - the active path is pinged only once it has been silent for a third of its
//!   timeout (any authenticated packet, data and acks included, proves it
//!   alive); every standby is pinged every `standby_probe_interval_ms` so it
//!   stays warm and its RTT is known (ADR-127). [`TransportEngine::next_deadline`]
//!   tells the caller when the next tick has work, so an idle session does
//!   not wake on a fixed timer;
//! - the active path is the lowest-ranked ready path (direct, then Tailscale,
//!   then relay), tie-broken by smoothed RTT;
//! - losing the active path fails over immediately (the session layer
//!   retransmits every unacknowledged record on the new path);
//! - switching back to a better path requires a sustained margin for
//!   `switch_confirmations` probes, so a 2 ms RTT wobble cannot flap the path;
//! - how long a path may stay silent depends on its kind: a LAN socket answers
//!   in milliseconds, a relay over cellular can stall for seconds (ADR-091);
//! - once the session is established, a failed path is re-dialed with a
//!   jittered backoff ([`Effect::Redial`]). While no path is left the session
//!   is `degraded`, not over: the engine keeps re-dialing for the daemon's
//!   resume grace and only then reports `offline`.

use std::collections::{BTreeMap, VecDeque};

use chrono::Utc;
use rein_protocol::{
    TransportPathKind, TransportPathState, TransportPathStatus, TransportSessionState,
    TransportStatus,
};

use crate::keys::DeviceIdentity;
use crate::noise::{Handshake, HandshakeConfig, NoiseError, RekeyLimits, SecureChannel};
use crate::session::{AppFrame, Incoming, IncomingKind, ResumeTicket, SessionError, SessionLayer};
use crate::wire::{
    Control, OpenMode, Packet, PacketKind, Record, RecordKind, RejectReason, SessionId, TOKEN_LEN,
    WireError, decode_handshake_welcome, encode_handshake_open,
};

/// Opaque handle for one candidate path.
pub type PathId = u32;

/// A candidate path to probe and, when chosen, carry the session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PathSpec {
    /// Physical kind, which drives preference.
    pub kind: TransportPathKind,
    /// Endpoint for the status bar and diagnostics.
    pub endpoint: String,
}

/// Engine tuning. Defaults are the shipping values.
#[derive(Clone, Debug)]
pub struct EngineConfig {
    /// Logical session id, stable for the life of the app session.
    pub session_id: SessionId,
    /// This device's identity.
    pub identity: DeviceIdentity,
    /// The daemon's pinned X25519 static key from the pairing payload.
    pub daemon_public: [u8; 32],
    /// One-time pairing PSK, when pairing without the relay.
    pub psk: Option<[u8; TOKEN_LEN]>,
    /// Persisted resume ticket for a reconnect.
    pub resume: Option<ResumeTicket>,
    /// Rekey policy.
    pub rekey: RekeyLimits,
    /// Maximum application frames held outside the session's retransmit
    /// window: before the session is established, and while the window is
    /// full (every path down, or the peer slow to acknowledge).
    pub max_queued_frames: usize,
    /// The same limit in payload bytes. A send beyond either limit is refused
    /// with backpressure; a frame it accepted is never dropped.
    pub max_queued_bytes: usize,
    /// Retransmit timeout.
    pub rto_ms: u64,
    /// How often a standby (ready, not active) path is pinged. Below the
    /// daemon's own idle cut (`SecureOptions::path_timeout`, 5 s in every
    /// shipped daemon), so a standby is never closed for being quiet.
    pub standby_probe_interval_ms: u64,
    /// The active path is pinged once it has carried no authenticated packet
    /// for its kind's timeout divided by this. Traffic and acknowledgements
    /// count, so a busy session sends no probes on its active path beyond an
    /// RTT refresh every `standby_probe_interval_ms`.
    pub active_probe_divisor: u64,
    /// How long a direct path may go without any authenticated packet before
    /// it is declared dead. Also the floor for the other kinds, so raising it
    /// raises every path's limit.
    pub path_timeout_ms: u64,
    /// The same limit for a Tailscale path (never below `path_timeout_ms`).
    pub tailscale_path_timeout_ms: u64,
    /// The same limit for a relay path (never below `path_timeout_ms`).
    pub relay_path_timeout_ms: u64,
    /// How long the daemon keeps a detached session resumable. While no path
    /// is usable the engine re-dials for this long, counted from the last
    /// authenticated packet, before it reports the session offline.
    pub resume_grace_ms: u64,
    /// First re-dial delay after a path fails.
    pub redial_initial_ms: u64,
    /// Longest re-dial delay while no path is usable.
    pub redial_max_ms: u64,
    /// Longest re-dial delay for a failed standby while another path carries
    /// the session, so a better path comes back without hammering a dead one.
    pub standby_redial_max_ms: u64,
    /// After [`TransportEngine::redial_now`], how long a ready path has to
    /// answer before it is treated as dead (a socket that silently died while
    /// the device slept).
    pub wake_probe_timeout_ms: u64,
    /// How long a path whose handshake finished may wait for the daemon's first
    /// reply (`Welcome`) before it is declared dead. The daemon records a new
    /// pairing durably between the handshake and `Welcome`, which on a slow or
    /// loaded disk takes far longer than a probe round trip, so this is a
    /// separate, longer limit than `path_timeout_ms`. It matches the daemon's
    /// own pre-attach handshake deadline.
    pub establish_timeout_ms: u64,
    /// How long to coalesce acknowledgements.
    pub ack_delay_ms: u64,
    /// RTT margin a same-class path must beat by to trigger a switch back.
    pub switch_margin_ms: u32,
    /// Consecutive probes a better path must win before switching.
    pub switch_confirmations: u32,
}

impl EngineConfig {
    /// Builds a config with the shipping defaults.
    pub fn new(session_id: SessionId, identity: DeviceIdentity, daemon_public: [u8; 32]) -> Self {
        Self {
            session_id,
            identity,
            daemon_public,
            psk: None,
            resume: None,
            rekey: RekeyLimits::default(),
            max_queued_frames: 1024,
            max_queued_bytes: 8 * 1024 * 1024,
            rto_ms: 250,
            standby_probe_interval_ms: 3_000,
            active_probe_divisor: 3,
            path_timeout_ms: 1_500,
            tailscale_path_timeout_ms: 3_000,
            relay_path_timeout_ms: 4_000,
            resume_grace_ms: 120_000,
            redial_initial_ms: 250,
            redial_max_ms: 5_000,
            standby_redial_max_ms: 30_000,
            wake_probe_timeout_ms: 1_500,
            establish_timeout_ms: 10_000,
            ack_delay_ms: 40,
            switch_margin_ms: 40,
            switch_confirmations: 2,
        }
    }

    /// How long the active path of `kind` may stay silent before it is
    /// probed.
    pub fn active_probe_after(&self, kind: TransportPathKind) -> u64 {
        (self.path_timeout_for(kind) / self.active_probe_divisor.max(1)).max(1)
    }

    /// How long a path of `kind` may stay silent before it is declared dead.
    pub fn path_timeout_for(&self, kind: TransportPathKind) -> u64 {
        match kind {
            TransportPathKind::Direct => self.path_timeout_ms,
            TransportPathKind::Tailscale => {
                self.tailscale_path_timeout_ms.max(self.path_timeout_ms)
            }
            TransportPathKind::Relay => self.relay_path_timeout_ms.max(self.path_timeout_ms),
        }
    }
}

/// Something the engine wants the caller to do.
#[derive(Clone, Debug, PartialEq)]
pub enum Effect {
    /// Write these bytes to the path's socket as one binary message.
    Send {
        /// Path to write on.
        path: PathId,
        /// Fully framed packet.
        packet: Vec<u8>,
    },
    /// An application frame arrived; hand it to the protocol client.
    Frame(AppFrame),
    /// Transport state changed; surface it to the UI.
    Status(TransportStatus),
    /// The session is established and the resume token should be persisted.
    Established(ResumeTicket),
    /// Open a fresh socket for this path, replacing any socket it still has,
    /// then call [`TransportEngine::on_path_open`] once it opens (or
    /// [`TransportEngine::on_path_closed`] if it cannot). A relay path mints a
    /// new relay URL and connection id for the new socket. The logical session
    /// is resumed with its ticket, so no application state is replayed.
    Redial {
        /// Path to re-dial.
        path: PathId,
    },
    /// The session is over and cannot recover.
    Closed {
        /// Human-readable reason.
        reason: String,
    },
}

/// The close reason the engine reports when the daemon refused its resume
/// ticket because the session is gone. The caller should start a fresh
/// session at once (new session id, no ticket) instead of backing off.
pub const SESSION_EXPIRED_REASON: &str = "session expired";

/// The status detail while a relay path waits to reconnect to a restarting
/// relay.
pub const RELAY_RESTARTING_DETAIL: &str = "relay_restarting";

/// Shortest wait before re-dialing a restarting relay, giving daemons time to
/// re-register first so clients do not trip `daemon_offline` (ADR-178).
const RELAY_RESTART_MIN_JITTER_MS: u64 = 800;

/// Longest wait before re-dialing a restarting relay (stays under the 3 s
/// recovery budget while giving daemons a 0–1.5 s herd-spread window).
const RELAY_RESTART_MAX_JITTER_MS: u64 = 2_200;

/// Minimum time a path must stay `Ready` before its redial backoff resets, so a
/// flapping peer that accepts, sends one frame and drops keeps exponential
/// backoff (ADR-092, ADR-178).
const STABLE_CONNECTION_MS: u64 = 5_000;

/// While a better path is waiting for its switch-back confirmations, how soon
/// the next evaluation runs.
const SWITCH_EVALUATE_MS: u64 = 25;

/// The close reason when no path came back within the resume grace.
pub const RESUME_GRACE_EXPIRED_REASON: &str = "no path came back within the resume grace";

struct PathRuntime {
    spec: PathSpec,
    state: TransportPathState,
    handshake: Option<Handshake>,
    channel: Option<SecureChannel>,
    rtt_ms: Option<u32>,
    last_probe_ms: u64,
    last_packet_ms: u64,
    pending_ping: Option<(u64, u64)>,
    failure: Option<String>,
    /// Whether the handshake in flight mixed the one-time PSK in.
    used_psk: bool,
    /// Whether an authenticated record has arrived on the current channel.
    /// Until then the longer `establish_timeout_ms` applies.
    confirmed: bool,
    /// When a scheduled re-dial is due.
    redial_at: Option<u64>,
    /// When the engine asked the caller to re-dial and is waiting for the
    /// socket to open.
    dialing_since: Option<u64>,
    /// Consecutive re-dials that did not reach `Welcome`.
    redial_attempts: u32,
    /// A wake probe's deadline; see [`TransportEngine::redial_now`].
    wake_deadline: Option<u64>,
    /// `Open` was sent on the current channel and its `Welcome` has not come.
    awaiting_welcome: bool,
    /// This Open was sent after a silent close, so losing it too can
    /// confirm an older daemon's refusal of the ticket.
    open_after_refusal: bool,
    /// That `Open` presented the resume ticket. Only such an `Open` can be
    /// refused as a stale resume; a ticketless one that loses a race to the
    /// session's first `Welcome` is dropped for a different reason.
    open_token: Option<[u8; TOKEN_LEN]>,
    /// Detect an Open overtaken by traffic on a sibling path.
    open_positions: (u64, u64),
    /// The scheduled re-dial time was asked for (a restarting relay) and is
    /// not pulled forward by the backoff.
    redial_pinned: bool,
    /// When this path last became the active path. A standby is probed only
    /// every few seconds, so its silence is counted from here once promoted.
    active_since_ms: u64,
    /// When the current handshake message 1 was sent, for initial RTT seeding.
    handshake_sent_ms: Option<u64>,
    /// Whether message 1 carried a piggybacked `Control::Open` (plain `IK`).
    piggybacked_open: bool,
    /// When this path last emitted `Effect::Redial`, to guard immediate first
    /// re-dials against tight reconnect loops.
    last_redial_ms: Option<u64>,
    /// When this path most recently reached `Ready` (received `Welcome`), used
    /// to clear redial backoff only after [`STABLE_CONNECTION_MS`].
    ready_since_ms: Option<u64>,
}

/// One client transport session across several paths.
pub struct TransportEngine {
    config: EngineConfig,
    /// The native driver uses wall time. Browser adapters already pace
    /// the engine clock, so their retransmit interval must stay fixed.
    native_relay_pacing: bool,
    #[cfg(feature = "native")]
    relay_flight: Option<Box<crate::server_session::Retransmit>>,
    session: SessionLayer,
    paths: BTreeMap<PathId, PathRuntime>,
    next_path_id: PathId,
    active: Option<PathId>,
    better_candidate: Option<(PathId, u32)>,
    /// A new RTT put another path ahead of the active one since paths were
    /// last ranked; [`Self::next_deadline`] asks for a tick at once so the
    /// switch is considered now rather than at the next probe.
    ranking_stale: bool,
    established: bool,
    closed: bool,
    queued: VecDeque<AppFrame>,
    queued_bytes: usize,
    ticket: Option<ResumeTicket>,
    next_nonce: u64,
    last_status_key: String,
    /// When the last authenticated packet arrived on any path.
    last_authenticated_ms: u64,
    /// Jitter source, seeded from the session id.
    rng: u64,
    /// A ticketed Open went unanswered since the last Welcome.
    saw_silent_refusal: bool,
    /// Before the first Welcome, retry once on a path that reached Open.
    pending_resume_retry: Option<PathId>,
    /// Random identifier for this engine instance so the daemon can
    /// distinguish a fresh restart from a continuing multipath engine (ADR-178).
    engine_id: u64,
}

impl std::fmt::Debug for TransportEngine {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("TransportEngine")
            .field("session_id", &hex::encode(self.config.session_id))
            .field("active", &self.active)
            .field("paths", &self.paths.keys().collect::<Vec<_>>())
            .field("established", &self.established)
            .field("closed", &self.closed)
            .finish_non_exhaustive()
    }
}

impl TransportEngine {
    /// Creates an engine for `config`.
    pub fn new(config: EngineConfig) -> Result<Self, EngineError> {
        if config.daemon_public == [0u8; 32] {
            return Err(EngineError::Protocol("daemon public key is all zeroes"));
        }
        // A persisted ticket must be sent in the first `Open` on every path.
        // Without it the daemon sees a new session with an id it already holds
        // and rejects the path, so a reconnect could never resume.
        if let Some(resume) = config.resume
            && resume.session_id != config.session_id
        {
            return Err(EngineError::Protocol(
                "resume ticket belongs to a different session",
            ));
        }
        let ticket = config.resume;
        let mut engine_id_bytes = [0u8; 8];
        getrandom::fill(&mut engine_id_bytes)
            .map_err(|_| EngineError::Protocol("could not generate engine id"))?;
        let engine_id = u64::from_le_bytes(engine_id_bytes);
        Ok(Self {
            native_relay_pacing: false,
            #[cfg(feature = "native")]
            relay_flight: None,
            session: SessionLayer::new(),
            paths: BTreeMap::new(),
            next_path_id: 1,
            active: None,
            better_candidate: None,
            ranking_stale: false,
            established: false,
            closed: false,
            queued: VecDeque::new(),
            queued_bytes: 0,
            ticket,
            next_nonce: 1,
            last_status_key: String::new(),
            last_authenticated_ms: 0,
            rng: seed_from(&config.session_id),
            saw_silent_refusal: false,
            pending_resume_retry: None,
            engine_id,
            config,
        })
    }

    fn open_mode(&self) -> OpenMode {
        if self.established {
            OpenMode::Continuing(self.engine_id)
        } else {
            OpenMode::Fresh(self.engine_id)
        }
    }

    /// Session id.
    pub fn session_id(&self) -> &SessionId {
        &self.config.session_id
    }

    /// Session id as hex.
    pub fn session_id_hex(&self) -> String {
        hex::encode(self.config.session_id)
    }

    /// Registers a candidate path and returns its handle.
    ///
    /// The caller must open the socket and then call [`Self::on_path_open`].
    pub fn add_path(&mut self, spec: PathSpec) -> PathId {
        let id = self.next_path_id;
        self.next_path_id += 1;
        self.paths.insert(
            id,
            PathRuntime {
                spec,
                state: TransportPathState::Probing,
                handshake: None,
                channel: None,
                rtt_ms: None,
                last_probe_ms: 0,
                last_packet_ms: 0,
                pending_ping: None,
                failure: None,
                used_psk: false,
                confirmed: false,
                redial_at: None,
                dialing_since: None,
                redial_attempts: 0,
                wake_deadline: None,
                awaiting_welcome: false,
                open_after_refusal: false,
                open_token: None,
                open_positions: (1, 1),
                redial_pinned: false,
                active_since_ms: 0,
                handshake_sent_ms: None,
                piggybacked_open: false,
                last_redial_ms: None,
                ready_since_ms: None,
            },
        );
        id
    }

    /// The path currently carrying application frames.
    pub fn active_path(&self) -> Option<PathId> {
        self.active
    }

    /// Whether the session completed a handshake and received a welcome.
    pub fn is_established(&self) -> bool {
        self.established
    }

    /// The resume ticket, once the daemon issued one.
    pub fn ticket(&self) -> Option<ResumeTicket> {
        self.ticket
    }

    /// Last smoothed RTT measured on a path.
    pub fn path_rtt(&self, path: PathId) -> Option<u32> {
        self.paths.get(&path).and_then(|runtime| runtime.rtt_ms)
    }

    /// Current path state.
    pub fn path_state(&self, path: PathId) -> Option<TransportPathState> {
        self.paths.get(&path).map(|runtime| runtime.state)
    }

    /// Starts the handshake on a path whose socket just opened.
    ///
    /// A resume ticket proves this device completed a handshake before, so the
    /// daemon has already allowlisted it, and a paired device must never mix
    /// the one-time pairing secret into a handshake. Even without a ticket the
    /// initiator starts with plain `IK`: a device that was admitted but lost
    /// its ticket (the socket dropped first) is allowlisted and the secret is
    /// long consumed, so a stale `IKpsk2` would never get a reply. Only a
    /// `NotPaired` reject restarts the path with the secret, once.
    pub fn on_path_open(&mut self, path: PathId, now_ms: u64) -> Result<Vec<Effect>, EngineError> {
        self.start_handshake(path, now_ms, false)
    }

    /// Initializes the plain `Noise_IK` handshake before dialing a WebSocket
    /// path and returns the encoded message 1 packet so native clients can
    /// carry it in the `x-rein-handshake` HTTP upgrade header (ADR-178).
    ///
    /// Clears `handshake_sent_ms` so pre-TCP connect time is not counted as the
    /// Noise round trip; callers seed RTT once the upgrade actually completes
    /// ([`Self::seed_path_rtt`]) or mark when a fallback binary frame hits the
    /// wire ([`Self::note_handshake_sent`]).
    pub fn prepare_upgrade_handshake(
        &mut self,
        path: PathId,
        now_ms: u64,
    ) -> Result<Vec<u8>, EngineError> {
        let effects = self.start_handshake(path, now_ms, false)?;
        if let Some(runtime) = self.paths.get_mut(&path) {
            runtime.handshake_sent_ms = None;
        }
        effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Send { packet, .. } => Some(packet),
                _ => None,
            })
            .ok_or(EngineError::Protocol("handshake produced no message 1"))
    }

    /// Marks the instant a previously prepared handshake message 1 actually hit
    /// the wire (for example on fallback to a 2.7.0 daemon that ignored the
    /// upgrade header).
    pub fn note_handshake_sent(&mut self, path: PathId, now_ms: u64) {
        if let Some(runtime) = self.paths.get_mut(&path) {
            runtime.handshake_sent_ms = Some(now_ms);
        }
    }

    /// Seeds a path's smoothed RTT from an out-of-band 1-RTT measurement (such
    /// as the HTTP upgrade + Noise response time after TCP connect).
    pub fn seed_path_rtt(&mut self, path: PathId, sample_ms: u32) {
        let sample = sample_ms.max(1);
        if let Some(runtime) = self.paths.get_mut(&path) {
            runtime.rtt_ms = Some(match runtime.rtt_ms {
                Some(previous) => ((u64::from(previous) * 3 + u64::from(sample)) / 4) as u32,
                None => sample,
            });
        }
    }

    fn start_handshake(
        &mut self,
        path: PathId,
        now_ms: u64,
        with_psk: bool,
    ) -> Result<Vec<Effect>, EngineError> {
        if self.closed {
            return Err(EngineError::Closed);
        }
        let psk = if with_psk && self.ticket.is_none() {
            self.config.psk.as_ref()
        } else {
            None
        };
        let token = self.ticket.map(|ticket| ticket.token);
        let (recv_next, send_next) = self.session.resume_state();
        let mode = self.open_mode();
        let open_payload = if psk.is_none() {
            Some(encode_handshake_open(&Control::Open {
                token,
                recv_next,
                send_next,
                mode,
            }))
        } else {
            None
        };
        let handshake_config = HandshakeConfig {
            session_id: &self.config.session_id,
            local_static: self.config.identity.noise_secret(),
            remote_static: Some(&self.config.daemon_public),
            psk,
        };
        let (handshake, message) = Handshake::start_initiator_with_payload(
            &handshake_config,
            open_payload.as_deref().unwrap_or(&[]),
        )?;
        let runtime = self
            .paths
            .get_mut(&path)
            .ok_or(EngineError::UnknownPath(path))?;
        let mut effects = Vec::new();
        runtime.used_psk = psk.is_some();
        runtime.confirmed = false;
        runtime.dialing_since = None;
        runtime.redial_at = None;
        runtime.wake_deadline = None;
        runtime.awaiting_welcome = false;
        runtime.piggybacked_open = open_payload.is_some();
        runtime.open_token = token;
        runtime.open_positions = (recv_next, send_next);
        runtime.handshake_sent_ms = Some(now_ms);
        runtime.handshake = Some(handshake);
        runtime.channel = None;
        runtime.state = TransportPathState::Probing;
        runtime.failure = None;
        runtime.last_packet_ms = now_ms;
        runtime.pending_ping = None;
        effects.push(Effect::Send {
            path,
            packet: Packet {
                kind: PacketKind::Handshake,
                session_id: self.config.session_id,
                body: message,
            }
            .encode(),
        });
        self.maybe_emit_status(&mut effects, false, None, true);
        Ok(effects)
    }

    /// Marks a path's socket closed.
    pub fn on_path_closed(&mut self, path: PathId, now_ms: u64) -> Vec<Effect> {
        self.close_path(path, now_ms, false)
    }

    /// Fails a path whose socket closed. `restarting` is a relay restart,
    /// which never counts as the daemon refusing anything.
    fn close_path(&mut self, path: PathId, now_ms: u64, restarting: bool) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.closed {
            return effects;
        }
        // An older daemon reads `Open`, finds no session for the ticket and
        // drops the socket without a reject. A close counts as that silent
        // refusal only when this path's own `Open` presented the ticket, no
        // other path carries the session (if one does, the daemon plainly
        // holds it), and it is not a relay restart. Once is a blip; twice is
        // the daemon refusing the ticket.
        let silently_refused = !restarting
            && self.active.is_none()
            && self
                .paths
                .get(&path)
                .is_some_and(|runtime| runtime.awaiting_welcome && runtime.open_token.is_some());
        if silently_refused {
            // One outage can drop all the Opens already in flight. Only
            // an Open sent after that outage can count as a second try.
            if self.paths[&path].open_after_refusal {
                self.end(&mut effects, SESSION_EXPIRED_REASON);
                return effects;
            }
            self.saw_silent_refusal = true;
            if !self.established {
                self.pending_resume_retry = Some(path);
            }
        }
        if let Some(runtime) = self.paths.get_mut(&path) {
            if runtime.state == TransportPathState::Disabled {
                return effects;
            }
            if let Some(since) = runtime.ready_since_ms
                && now_ms.saturating_sub(since) >= STABLE_CONNECTION_MS
            {
                runtime.redial_attempts = 0;
                runtime.last_redial_ms = None;
            }
            runtime.ready_since_ms = None;
            runtime.awaiting_welcome = false;
            runtime.open_token = None;
            runtime.piggybacked_open = false;
            runtime.handshake_sent_ms = None;
            runtime.state = TransportPathState::Failed;
            runtime.channel = None;
            runtime.handshake = None;
            runtime.pending_ping = None;
            runtime.dialing_since = None;
            runtime.wake_deadline = None;
            runtime.failure = Some("socket closed".into());
        }
        self.recover(now_ms, &mut effects);
        if !restarting {
            self.schedule_redials(now_ms, &mut effects);
        }
        self.maybe_emit_status(&mut effects, false, None, true);
        effects
    }

    /// The relay closed this path because it is restarting (WebSocket close
    /// 1012, `relay_restarting`). Like [`Self::on_path_closed`], except that
    /// the re-dial comes after 0–3 s of jitter instead of the backoff, and
    /// does not count as a failed attempt: the relay asked to be reconnected
    /// to soon.
    pub fn on_path_restarting(&mut self, path: PathId, now_ms: u64) -> Vec<Effect> {
        let mut effects = self.close_path(path, now_ms, true);
        if self.closed {
            return effects;
        }
        let span = RELAY_RESTART_MAX_JITTER_MS - RELAY_RESTART_MIN_JITTER_MS + 1;
        let jitter = RELAY_RESTART_MIN_JITTER_MS + (self.next_random() % span);
        if let Some(runtime) = self.paths.get_mut(&path)
            && runtime.state == TransportPathState::Failed
        {
            runtime.redial_at = Some(now_ms + jitter);
            runtime.redial_pinned = true;
            runtime.failure = Some(RELAY_RESTARTING_DETAIL.into());
        }
        self.schedule_redials(now_ms, &mut effects);
        // The restart only matters to the person when no other path carries
        // the session; otherwise the relay is a standby that comes back.
        let detail = self.active.is_none().then_some(RELAY_RESTARTING_DETAIL);
        self.maybe_emit_status(&mut effects, false, detail, true);
        effects
    }

    /// Stops using a path for good: the machine no longer advertises it. Its
    /// slot is gone from status and selection; if it carried the session,
    /// the session fails over (or becomes degraded) as if it had closed.
    pub fn remove_path(&mut self, path: PathId, now_ms: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.paths.remove(&path).is_none() || self.closed {
            return effects;
        }
        if self
            .better_candidate
            .is_some_and(|(candidate, _)| candidate == path)
        {
            self.better_candidate = None;
        }
        if self.active == Some(path) {
            self.active = None;
        }
        self.recover(now_ms, &mut effects);
        self.schedule_redials(now_ms, &mut effects);
        self.maybe_emit_status(&mut effects, false, Some("path withdrawn"), true);
        effects
    }

    /// Feeds one packet received on `path`.
    pub fn on_packet(
        &mut self,
        path: PathId,
        bytes: &[u8],
        now_ms: u64,
    ) -> Result<Vec<Effect>, EngineError> {
        if self.closed {
            return Err(EngineError::Closed);
        }
        // A socket the engine already gave up on (it timed out and is waiting
        // to be re-dialed) may still deliver a late packet. That is not a new
        // failure: drop it instead of failing the path again or erroring.
        if self.paths.get(&path).is_some_and(|runtime| {
            matches!(
                runtime.state,
                TransportPathState::Failed | TransportPathState::Disabled
            ) && runtime.handshake.is_none()
                && runtime.channel.is_none()
        }) {
            return Ok(Vec::new());
        }
        let packet = match Packet::decode(bytes) {
            Ok(packet) => packet,
            Err(error) => {
                self.fail_path(path, format!("malformed packet: {error}"));
                return Err(EngineError::Wire(error));
            }
        };
        if packet.session_id != self.config.session_id {
            self.fail_path(path, "packet for a different session".into());
            return Err(EngineError::Wire(WireError::WrongSession));
        }
        match packet.kind {
            PacketKind::Handshake => self.on_handshake(path, &packet.body, now_ms),
            PacketKind::Reject => {
                let parsed = packet.body.first().copied().and_then(RejectReason::from_u8);
                let reason = parsed
                    .map(RejectReason::as_str)
                    .unwrap_or("peer rejected the path");
                // A losing ticketless dial, or a refusal of a ticket already
                // rotated by a sibling Welcome, affects only that path. A
                // stale snapshot can be retried if the engine has advanced
                // since Open. Busy says nothing about the ticket's validity:
                // keep it and retry this path with the usual backoff.
                let current = self.ticket.map(|t| t.token);
                let refused_current = self.paths.get(&path).is_some_and(|p| {
                    parsed != Some(RejectReason::Busy)
                        && p.open_token.is_some()
                        && p.open_token == current
                        && (parsed != Some(RejectReason::PositionMismatch)
                            || p.open_positions == self.session.resume_state())
                });
                if refused_current || parsed == Some(RejectReason::Revoked) {
                    let reason = match parsed {
                        Some(RejectReason::Revoked | RejectReason::Unsupported) => reason,
                        _ => SESSION_EXPIRED_REASON,
                    };
                    let mut effects = Vec::new();
                    self.end(&mut effects, reason);
                    return Ok(effects);
                }
                let retry_with_psk = packet.body.first().copied().and_then(RejectReason::from_u8)
                    == Some(RejectReason::NotPaired)
                    && self.config.psk.is_some()
                    && self.ticket.is_none()
                    && self
                        .paths
                        .get(&path)
                        .is_some_and(|runtime| !runtime.used_psk);
                if retry_with_psk {
                    // The plain `IK` was refused as unpaired. Restart this
                    // path's handshake once, now mixing in the secret.
                    return self.start_handshake(path, now_ms, true);
                }
                self.fail_path(path, reason.to_owned());
                let mut effects = Vec::new();
                self.recover(now_ms, &mut effects);
                self.schedule_redials(now_ms, &mut effects);
                self.maybe_emit_status(&mut effects, false, Some(reason), true);
                if !self.established
                    && self.paths.values().all(|runtime| {
                        matches!(
                            runtime.state,
                            TransportPathState::Failed | TransportPathState::Disabled
                        )
                    })
                {
                    effects.push(Effect::Closed {
                        reason: reason.to_owned(),
                    });
                }
                Ok(effects)
            }
            PacketKind::Record => self.on_record(path, &packet.body, now_ms),
        }
    }

    /// Queues one application frame, sending it when a path is active.
    ///
    /// Frames enter the session in the order they were accepted. A frame that
    /// does not fit the retransmit window waits in a bounded overflow queue
    /// and moves into the window, still in order, as acknowledgements free
    /// it. Once the overflow is full the send is refused with
    /// `SessionError::Backpressure`; an accepted frame is never dropped.
    pub fn send(&mut self, frame: AppFrame, now_ms: u64) -> Result<Vec<Effect>, EngineError> {
        if self.closed {
            return Err(EngineError::Closed);
        }
        if frame.payload.len() > crate::DEFAULT_MAX_FRAME_BYTES {
            return Err(EngineError::Session(SessionError::FrameTooLarge {
                got: frame.payload.len(),
                max: crate::DEFAULT_MAX_FRAME_BYTES,
            }));
        }
        let mut effects = Vec::new();
        self.drain_queued(now_ms);
        if self.established && self.queued.is_empty() {
            match self.session.enqueue(frame.clone(), now_ms) {
                Ok(()) => {
                    self.flush(now_ms, false, &mut effects);
                    return Ok(effects);
                }
                Err(SessionError::Backpressure) => {}
                Err(error) => return Err(EngineError::Session(error)),
            }
        }
        if self.queued.len() >= self.config.max_queued_frames
            || self.queued_bytes + frame.payload.len() > self.config.max_queued_bytes
        {
            return Err(EngineError::Session(SessionError::Backpressure));
        }
        self.queued_bytes += frame.payload.len();
        self.queued.push_back(frame);
        Ok(effects)
    }

    /// Moves overflow frames into the session window, in order, while they fit.
    fn drain_queued(&mut self, now_ms: u64) {
        if !self.established {
            return;
        }
        while let Some(front) = self.queued.front() {
            match self.session.enqueue(front.clone(), now_ms) {
                Ok(()) => {}
                Err(SessionError::Backpressure) => return,
                // Checked at `send`; a frame that cannot ever fit is dropped
                // rather than blocking everything behind it.
                Err(_) => {}
            }
            if let Some(frame) = self.queued.pop_front() {
                self.queued_bytes -= frame.payload.len();
            }
        }
    }

    /// Frames accepted but not yet in the session window.
    pub fn queued_frames(&self) -> usize {
        self.queued.len()
    }

    /// Periodic work: liveness probes, retransmits, acks and path selection.
    pub fn tick(&mut self, now_ms: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.closed {
            return effects;
        }
        self.check_liveness(now_ms, &mut effects);
        if self.closed {
            return effects;
        }
        self.drain_received(&mut effects);
        if self.closed {
            return effects;
        }
        self.evaluate_active(now_ms, &mut effects);
        self.flush(now_ms, false, &mut effects);
        self.probe(now_ms, &mut effects);
        self.schedule_redials(now_ms, &mut effects);
        if self.closed {
            return effects;
        }
        self.maybe_emit_status(&mut effects, false, None, false);
        effects
    }

    /// Hands on received frames a drain left queued at its byte budget
    /// (ADR-211), one budget per tick, so a burst of compressed frames is
    /// inflated a few megabytes at a time rather than all at once.
    fn drain_received(&mut self, effects: &mut Vec<Effect>) {
        if !self.session.has_ready() {
            return;
        }
        if self.session.drain_ready().is_err() {
            // Only an authenticated daemon can have sent the record, and it
            // broke the record grammar: nothing after it can be trusted.
            self.end(effects, "the daemon sent a frame that could not be read");
            return;
        }
        for frame in self.session.take_deliveries() {
            effects.push(Effect::Frame(frame));
        }
    }

    /// Checks every path now and re-dials the failed ones without waiting for
    /// their backoff. For a wake from sleep, an app returning to the
    /// foreground or the network coming back.
    ///
    /// A ready path is probed at once and must answer within
    /// `wake_probe_timeout_ms` (or its normal timeout, if shorter); a socket
    /// that silently died while the device slept is then failed and re-dialed
    /// instead of being trusted for another few seconds. Before the session is
    /// established this only probes: the first connection is the caller's to
    /// retry.
    pub fn redial_now(&mut self, now_ms: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.closed {
            return effects;
        }
        let timeout = self.config.wake_probe_timeout_ms;
        let established = self.established;
        let mut probe = Vec::new();
        for (id, runtime) in &mut self.paths {
            match runtime.state {
                TransportPathState::Ready | TransportPathState::Active => {
                    let limit = self.config.path_timeout_for(runtime.spec.kind);
                    runtime.wake_deadline = Some(now_ms + timeout.min(limit));
                    // A probe already in flight is as good as a new one; its
                    // answer clears the deadline too.
                    if runtime.pending_ping.is_none() {
                        probe.push(*id);
                    }
                }
                TransportPathState::Failed if established && runtime.dialing_since.is_none() => {
                    runtime.redial_attempts = 0;
                    runtime.last_redial_ms = None;
                    runtime.redial_at = Some(now_ms);
                    runtime.redial_pinned = false;
                }
                _ => {}
            }
        }
        for path in probe {
            self.send_probe(path, now_ms, &mut effects);
        }
        effects.extend(self.tick(now_ms));
        effects
    }

    /// Closes the session and notifies the peer.
    pub fn close(&mut self, now_ms: u64) -> Vec<Effect> {
        let mut effects = Vec::new();
        if self.closed {
            return effects;
        }
        let _ = now_ms;
        if self.established {
            for path in self.ready_paths() {
                if self
                    .send_control(path, &Control::Close { code: 0 }, &mut effects)
                    .is_err()
                {
                    continue;
                }
            }
        }
        for runtime in self.paths.values_mut() {
            runtime.state = TransportPathState::Disabled;
            runtime.channel = None;
            runtime.handshake = None;
            runtime.redial_at = None;
            runtime.dialing_since = None;
        }
        self.closed = true;
        self.active = None;
        self.maybe_emit_status(&mut effects, false, Some("client closed the session"), true);
        effects
    }

    /// Ends the session from this side without notifying the daemon, because
    /// the daemon already refused it or no path can reach it.
    fn end(&mut self, effects: &mut Vec<Effect>, reason: &str) {
        for runtime in self.paths.values_mut() {
            runtime.state = TransportPathState::Disabled;
            runtime.channel = None;
            runtime.handshake = None;
            runtime.pending_ping = None;
            runtime.redial_at = None;
            runtime.dialing_since = None;
            runtime.wake_deadline = None;
        }
        self.closed = true;
        self.active = None;
        self.better_candidate = None;
        self.maybe_emit_status(effects, false, Some(reason), true);
        effects.push(Effect::Closed {
            reason: reason.to_owned(),
        });
    }

    /// The session state alone, without building a full status.
    pub fn state(&self) -> TransportSessionState {
        self.session_state()
    }

    /// A snapshot for the UI.
    pub fn status(&self) -> TransportStatus {
        self.build_status(false, None)
    }

    // ------------------------------------------------------------------
    // Packet handlers
    // ------------------------------------------------------------------

    fn on_handshake(
        &mut self,
        path: PathId,
        message: &[u8],
        now_ms: u64,
    ) -> Result<Vec<Effect>, EngineError> {
        let mut effects = Vec::new();
        let runtime = self
            .paths
            .get_mut(&path)
            .ok_or(EngineError::UnknownPath(path))?;
        runtime.last_packet_ms = now_ms;
        let handshake = runtime.handshake.as_mut().ok_or(EngineError::Protocol(
            "handshake message without a handshake",
        ))?;
        let payload = handshake.read_payload(message)?;
        let reply = handshake.write_reply(&[])?;
        let finished = handshake.is_finished();
        if let Some(reply) = reply {
            effects.push(Effect::Send {
                path,
                packet: Packet {
                    kind: PacketKind::Handshake,
                    session_id: self.config.session_id,
                    body: reply,
                }
                .encode(),
            });
        }
        if !finished {
            return Ok(effects);
        }
        let handshake = runtime.handshake.take().expect("handshake exists");
        let channel = handshake.into_channel(self.config.rekey)?;
        runtime.channel = Some(channel);
        let piggybacked = runtime.piggybacked_open;
        runtime.piggybacked_open = false;
        if let Some(sent_ms) = runtime.handshake_sent_ms.take()
            && now_ms > sent_ms
        {
            let sample = (now_ms - sent_ms) as u32;
            runtime.rtt_ms = Some(match runtime.rtt_ms {
                Some(previous) => ((u64::from(previous) * 3 + u64::from(sample)) / 4) as u32,
                None => sample,
            });
        }
        if piggybacked && let Some((welcome, ack, _ack_bits)) = decode_handshake_welcome(&payload) {
            runtime.confirmed = true;
            runtime.wake_deadline = None;
            runtime.awaiting_welcome = false;
            self.last_authenticated_ms = now_ms;
            self.on_control(path, welcome, ack, now_ms, &mut effects)?;
            // On a 1-RTT handshake (`New` or `Resume`), the daemon defers
            // creating the app session or attaching the path until it decrypts
            // our first transport record (`ee` proof-of-liveness, ADR-178). If
            // this path was accepted (`Ready`) and `flush` did not already send
            // a data record on it, send a bare `Ack` in the same flight so the
            // daemon confirms immediately without an extra RTT.
            let is_ready = self.paths.get(&path).is_some_and(|runtime| {
                matches!(
                    runtime.state,
                    TransportPathState::Ready | TransportPathState::Active
                )
            });
            if is_ready
                && !effects.iter().any(
                    |effect| matches!(effect, Effect::Send { path: target, .. } if *target == path),
                )
            {
                let (local_ack, local_ack_bits) = self.session.ack_state();
                let mut ack_effects = Vec::new();
                if self
                    .send_record(
                        path,
                        Record::ack(local_ack, local_ack_bits),
                        &mut ack_effects,
                    )
                    .is_ok()
                {
                    // Queue the proof-of-liveness record before `Established`
                    // so the socket transmits it immediately.
                    ack_effects.extend(effects);
                    effects = ack_effects;
                }
            }
            return Ok(effects);
        }
        runtime.confirmed = false;
        // The channel is up but the daemon has not taken the session yet: a
        // path is usable (Ready, so it can become Active and carry frames)
        // only once its own authenticated `Welcome` arrives. A resume the
        // daemon has not confirmed must never look online or pull traffic
        // off a working standby.
        runtime.state = TransportPathState::Probing;
        runtime.awaiting_welcome = true;
        runtime.open_after_refusal = self.saw_silent_refusal;
        self.pending_resume_retry = None;
        let token = self.ticket.map(|ticket| ticket.token);
        let (recv_next, send_next) = self.session.resume_state();
        runtime.open_token = token;
        runtime.open_positions = (recv_next, send_next);
        let mode = self.open_mode();
        self.send_control(
            path,
            &Control::Open {
                token,
                recv_next,
                send_next,
                mode,
            },
            &mut effects,
        )?;
        self.maybe_emit_status(&mut effects, false, None, true);
        Ok(effects)
    }

    fn on_record(
        &mut self,
        path: PathId,
        ciphertext: &[u8],
        now_ms: u64,
    ) -> Result<Vec<Effect>, EngineError> {
        let mut effects = Vec::new();
        let mut plaintext = {
            let runtime = self
                .paths
                .get_mut(&path)
                .ok_or(EngineError::UnknownPath(path))?;
            runtime.last_packet_ms = now_ms;
            let Some(channel) = runtime.channel.as_mut() else {
                self.fail_path(path, "record before the handshake finished".into());
                return Err(EngineError::Protocol("record before handshake"));
            };
            match channel.open(ciphertext) {
                Ok(plaintext) => {
                    runtime.confirmed = true;
                    runtime.wake_deadline = None;
                    self.last_authenticated_ms = now_ms;
                    plaintext
                }
                Err(error) => {
                    self.fail_path(path, format!("record did not authenticate: {error}"));
                    return Err(EngineError::Noise(error));
                }
            }
        };
        let record = match Record::decode_plaintext(&plaintext) {
            Ok(record) => record,
            Err(error) => {
                self.fail_path(path, format!("malformed record: {error}"));
                return Err(EngineError::Wire(error));
            }
        };
        // Wipe the plaintext after decoding; the record owns its own payload.
        plaintext.fill(0);
        match record.kind {
            RecordKind::Data | RecordKind::Ack => {
                // A lost relay Pong must not suppress all future probes.
                // Retire its sample only after authenticated progress and
                // a full timeout, leaving the next probe to the normal tick.
                if self.active == Some(path)
                    && let Some(runtime) = self.paths.get_mut(&path)
                    && runtime.spec.kind == TransportPathKind::Relay
                    && let Some((_, sent)) = runtime.pending_ping
                    && now_ms.saturating_sub(sent)
                        >= self.config.path_timeout_for(runtime.spec.kind)
                {
                    runtime.pending_ping = None;
                }
                if let Some(runtime) = self.paths.get_mut(&path)
                    && let Some(since) = runtime.ready_since_ms
                    && now_ms.saturating_sub(since) >= STABLE_CONNECTION_MS
                {
                    runtime.redial_attempts = 0;
                    runtime.last_redial_ms = None;
                }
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
                #[cfg(feature = "native")]
                if let Some(flight) = &mut self.relay_flight {
                    let advanced = incoming.ack > self.session.peer_ack();
                    if self.active == Some(path) || advanced {
                        let bits = if self.active == Some(path) {
                            incoming.ack_bits
                        } else {
                            0
                        };
                        flight.on_ack(incoming.ack, bits, now_ms, advanced);
                    }
                }
                self.session.on_record(incoming, now_ms)?;
                for frame in self.session.take_deliveries() {
                    effects.push(Effect::Frame(frame));
                }
                // An acknowledgement may have freed room for frames waiting
                // outside the window; send them now, not at the next tick.
                if !self.queued.is_empty() {
                    self.flush(now_ms, false, &mut effects);
                }
            }
            RecordKind::Control => {
                let control = Control::decode(&record.payload)?;
                #[cfg(feature = "native")]
                if self.active == Some(path)
                    && let Some(flight) = &mut self.relay_flight
                    && let Control::Pong { nonce, sent_ms } = &control
                {
                    flight.on_pong(
                        &mut self.session,
                        record.ack,
                        record.ack_bits,
                        (*nonce, *sent_ms),
                        now_ms,
                    );
                }
                self.on_control(path, control, record.ack, now_ms, &mut effects)?;
            }
        }
        Ok(effects)
    }

    fn apply_peer_ack(&mut self, ack: u64, _now_ms: u64) {
        if ack > self.session.peer_ack() && ack < self.session.next_seq() {
            #[cfg(feature = "native")]
            if let Some(flight) = &mut self.relay_flight {
                flight.on_ack(ack, 0, _now_ms, true);
            }
            self.session.apply_peer_position(ack + 1);
        }
    }

    fn on_control(
        &mut self,
        path: PathId,
        control: Control,
        header_ack: u64,
        now_ms: u64,
        effects: &mut Vec<Effect>,
    ) -> Result<(), EngineError> {
        match control {
            Control::Welcome {
                token,
                recv_next,
                send_next,
            } => {
                let ticket = ResumeTicket {
                    session_id: self.config.session_id,
                    token,
                };
                if self.established {
                    if self.ticket != Some(ticket)
                        || recv_next > self.session.next_seq()
                        || header_ack >= self.session.next_seq()
                    {
                        self.fail_path(path, "conflicting welcome".into());
                        self.recover(now_ms, effects);
                        self.schedule_redials(now_ms, effects);
                        self.maybe_emit_status(effects, false, None, true);
                        return Ok(());
                    }
                    self.apply_peer_ack(header_ack.max(recv_next.saturating_sub(1)), now_ms);
                } else {
                    // Before establishment writes are held in queued, outside
                    // the sequence window. A legacy 2-RTT daemon may still
                    // retransmit from 1 even when send_next is higher.
                    let legacy = self.paths.get(&path).is_some_and(|p| p.awaiting_welcome);
                    self.session
                        .set_resume_state(if legacy { 1 } else { send_next }, recv_next);
                    self.ticket = Some(ticket);
                }
                let first = !self.established;
                self.established = true;
                if let Some(runtime) = self.paths.get_mut(&path) {
                    runtime.state = TransportPathState::Ready;
                    runtime.failure = None;
                    runtime.ready_since_ms = Some(now_ms);
                    runtime.open_token = Some(token);
                    runtime.awaiting_welcome = false;
                }
                if self.saw_silent_refusal {
                    self.saw_silent_refusal = false;
                    self.pending_resume_retry = None;
                    // A sibling still waiting for its Welcome is no longer
                    // retrying a refused ticket either.
                    for path in self.paths.values_mut() {
                        path.open_after_refusal = false;
                    }
                }
                self.last_authenticated_ms = now_ms;
                if first {
                    effects.push(Effect::Established(ticket));
                }
                // switch_to owns the replay. A standby Welcome can free
                // window space, but does not invalidate any in-flight sends.
                let previous = self.active;
                self.evaluate_active(now_ms, effects);
                if self.active == previous {
                    self.flush(now_ms, false, effects);
                }
                self.maybe_emit_status(effects, true, Some("session established"), true);
            }
            Control::Ping { nonce, sent_ms } => {
                self.apply_peer_ack(header_ack, now_ms);
                self.send_control(path, &Control::Pong { nonce, sent_ms }, effects)?;
            }
            Control::Pong { nonce, sent_ms } => {
                self.apply_peer_ack(header_ack, now_ms);
                if let Some(runtime) = self.paths.get_mut(&path)
                    && runtime
                        .pending_ping
                        .is_some_and(|(pending, _)| pending == nonce)
                {
                    let sample = now_ms.saturating_sub(sent_ms).max(1) as u32;
                    runtime.rtt_ms = Some(match runtime.rtt_ms {
                        Some(previous) => {
                            ((u64::from(previous) * 3 + u64::from(sample)) / 4) as u32
                        }
                        None => sample,
                    });
                    runtime.pending_ping = None;
                    runtime.failure = None;
                    // A sample that puts another path ahead of the active one
                    // is worth ranking at once rather than at the next probe;
                    // one that changes nothing costs no extra wake-up.
                    if self.active.is_some()
                        && self.ranked_ready_paths().first().copied() != self.active
                    {
                        self.ranking_stale = true;
                    }
                    // The RTT is part of the status; report it now rather
                    // than at the next tick, which may be seconds away.
                    self.maybe_emit_status(effects, false, None, false);
                }
            }
            Control::Close { code } => {
                // The daemon sends Close only when the logical session is over
                // (the device was revoked, or the daemon is shutting down), so
                // this is final and not a path-local failure: ending the session
                // immediately is what tells the app a revocation happened.
                self.end(effects, &format!("the daemon closed the session ({code})"));
            }
            Control::Open { .. } => {
                return Err(EngineError::Protocol("client received Open"));
            }
        }
        Ok(())
    }

    // ------------------------------------------------------------------
    // Sending
    // ------------------------------------------------------------------

    #[cfg(feature = "native")]
    pub(crate) fn enable_native_relay_pacing(&mut self) {
        self.native_relay_pacing = true;
    }

    fn outgoing_batch(
        &mut self,
        now_ms: u64,
        all: bool,
    ) -> (Vec<crate::session::Outgoing>, Option<Control>) {
        #[cfg(feature = "native")]
        if let Some(flight) = &mut self.relay_flight {
            // Allocate from the same counter as health checks so a late
            // health Pong cannot be mistaken for a missing record.
            let batch = flight.send_batch(&mut self.session, now_ms, all, Some(self.next_nonce));
            if batch.1.is_some() {
                self.next_nonce += 1;
            }
            return batch;
        }
        if all {
            let relay = self
                .active
                .and_then(|id| self.paths.get(&id))
                .is_some_and(|path| path.spec.kind == TransportPathKind::Relay);
            self.session.begin_client_replay(relay);
        }
        (self.session.sendable(now_ms, self.config.rto_ms, all), None)
    }

    fn session_deadline(&self) -> Option<u64> {
        #[cfg(feature = "native")]
        if let Some(flight) = &self.relay_flight {
            return flight.next_deadline(&self.session, self.config.ack_delay_ms);
        }
        self.session
            .next_deadline(self.config.rto_ms, self.config.ack_delay_ms)
    }

    fn flush(&mut self, now_ms: u64, all: bool, effects: &mut Vec<Effect>) {
        if !self.established {
            return;
        }
        // Acknowledgements may have freed window space since the last flush.
        self.drain_queued(now_ms);
        let Some(active) = self.active else {
            return;
        };
        let (ack, ack_bits) = self.session.ack_state();
        let (records, probe) = self.outgoing_batch(now_ms, all);
        for outgoing in records {
            let record = Record {
                kind: RecordKind::Data,
                binary: outgoing.binary,
                compressed: outgoing.compressed,
                inflates: true,
                msg_id: outgoing.msg_id,
                frag_index: outgoing.frag_index,
                frag_last: outgoing.frag_last,
                seq: outgoing.seq,
                ack,
                ack_bits,
                payload: outgoing.payload.to_vec(),
            };
            if let Err(error) = self.send_record(active, record, effects) {
                self.fail_path(active, format!("write failed: {error}"));
                // Recovery replays the window on the replacement path.
                self.recover(now_ms, effects);
                return;
            }
        }
        if let Some(probe) = probe
            && let Err(error) = self.send_control(active, &probe, effects)
        {
            self.fail_path(active, format!("probe failed: {error}"));
            self.recover(now_ms, effects);
            return;
        }
        if self.session.should_ack(now_ms, self.config.ack_delay_ms) {
            let record = Record::ack(ack, ack_bits);
            let _ = self.send_record(active, record, effects);
        }
    }

    fn send_record(
        &mut self,
        path: PathId,
        mut record: Record,
        effects: &mut Vec<Effect>,
    ) -> Result<(), EngineError> {
        // Every record says this engine inflates compressed frames, so the
        // daemon may compress bulk frames for it (ADR-211). An older daemon
        // ignores the byte.
        record.inflates = true;
        let plaintext = record.encode_plaintext()?;
        let runtime = self
            .paths
            .get_mut(&path)
            .ok_or(EngineError::UnknownPath(path))?;
        let channel = runtime
            .channel
            .as_mut()
            .ok_or(EngineError::Protocol("path is not ready"))?;
        let ciphertext = channel.seal(&plaintext)?;
        effects.push(Effect::Send {
            path,
            packet: Packet {
                kind: PacketKind::Record,
                session_id: self.config.session_id,
                body: ciphertext,
            }
            .encode(),
        });
        Ok(())
    }

    fn send_control(
        &mut self,
        path: PathId,
        control: &Control,
        effects: &mut Vec<Effect>,
    ) -> Result<(), EngineError> {
        let (ack, ack_bits) = self.session.ack_state();
        let mut record = Record::control(control);
        record.ack = ack;
        record.ack_bits = ack_bits;
        self.send_record(path, record, effects)
    }

    // ------------------------------------------------------------------
    // Path health and selection
    // ------------------------------------------------------------------

    fn probe(&mut self, now_ms: u64, effects: &mut Vec<Effect>) {
        let paths: Vec<PathId> = self.ready_paths();
        for path in paths {
            let due = self.probe_due_at(path);
            if due.is_some_and(|due| due <= now_ms) {
                self.send_probe(path, now_ms, effects);
            }
        }
    }

    /// When a ready path is next pinged, or `None` while a ping is in flight
    /// (its answer, or its timeout, comes first).
    ///
    /// The active path is pinged only after it has been silent for a third of
    /// its timeout, so a ping answers well within the timeout; data and acks
    /// keep it alive without any ping, apart from an RTT refresh at the
    /// standby cadence. A standby is pinged every `standby_probe_interval_ms`.
    fn probe_due_at(&self, path: PathId) -> Option<u64> {
        let runtime = self.paths.get(&path)?;
        if runtime.pending_ping.is_some()
            || !matches!(
                runtime.state,
                TransportPathState::Ready | TransportPathState::Active
            )
        {
            return None;
        }
        if runtime.rtt_ms.is_none() {
            // Never measured: ping at once, so selection knows its RTT.
            return Some(0);
        }
        let refresh = runtime
            .last_probe_ms
            .saturating_add(self.config.standby_probe_interval_ms);
        if self.active == Some(path) {
            let heard = runtime.last_packet_ms.max(runtime.active_since_ms);
            let idle = heard.saturating_add(self.config.active_probe_after(runtime.spec.kind));
            Some(idle.min(refresh))
        } else {
            Some(refresh)
        }
    }

    /// When this path is declared dead if nothing else happens, or `None`
    /// when no limit applies (failed, disabled, or idle without a socket).
    fn liveness_deadline(&self, id: PathId, runtime: &PathRuntime) -> Option<u64> {
        if matches!(
            runtime.state,
            TransportPathState::Failed | TransportPathState::Disabled
        ) {
            return None;
        }
        let path_limit = self.config.path_timeout_for(runtime.spec.kind);
        let mut establish_limit = self.config.establish_timeout_ms.max(path_limit);
        if self.native_relay_pacing && runtime.spec.kind == TransportPathKind::Relay {
            establish_limit = establish_limit.max(20_000);
        }
        if let Some(since) = runtime.dialing_since {
            // The caller is opening a socket for a re-dial. Bound it, so a
            // dial that never resolves cannot stall recovery.
            return Some(since.saturating_add(establish_limit));
        }
        // A handshake in flight is bounded too: a peer that accepts the
        // socket and never answers must not hold the path.
        let silence = if runtime.channel.is_none() && runtime.handshake.is_none() {
            None
        } else if !runtime.confirmed {
            Some(runtime.last_packet_ms.saturating_add(establish_limit))
        } else if self.active == Some(id) {
            // Pinged after a third of the limit, so a live path always
            // answers in time. Counted from the promotion too: a standby that
            // was quiet between its pings is not dead the moment it is chosen
            // (a stale one gets a wake deadline instead, in `switch_to`). A
            // ping still owed from its standby days counts on direct paths.
            // Native links deliver a packet only once the whole record
            // has arrived. At 64 kbit/s a full record takes over 8 s
            // (11 s with base64). Keep the early ping and explicit wake
            // deadline, but give a queued Pong time to follow that record.
            let silence_limit =
                if self.native_relay_pacing && runtime.spec.kind == TransportPathKind::Relay {
                    path_limit.max(15_000)
                } else {
                    path_limit
                };
            let heard = runtime
                .last_packet_ms
                .max(runtime.active_since_ms)
                .saturating_add(silence_limit);
            if runtime.spec.kind == TransportPathKind::Relay {
                // A relay Pong can be behind a whole download window. Each
                // authenticated record is evidence of progress on this path.
                Some(heard)
            } else {
                let ping = runtime
                    .pending_ping
                    .map(|(_, sent)| sent.saturating_add(path_limit));
                Some(ping.map_or(heard, |ping| ping.min(heard)))
            }
        } else {
            // A standby is quiet between its pings: an unanswered ping fails
            // it after the limit, and long silence is a backstop.
            let ping = runtime
                .pending_ping
                .map(|(_, sent)| sent.saturating_add(path_limit));
            let backstop = runtime
                .last_packet_ms
                .saturating_add(self.config.standby_probe_interval_ms)
                .saturating_add(path_limit);
            Some(ping.map_or(backstop, |ping| ping.min(backstop)))
        };
        [silence, runtime.wake_deadline].into_iter().flatten().min()
    }

    /// The earliest time at which [`Self::tick`] has work: a ping, a
    /// retransmit, a coalesced ack, a re-dial, a path or wake timeout, a
    /// switch-back confirmation or the end of the resume grace. `None` once
    /// the session is closed. Packets, sends and `redial_now` can only make it
    /// earlier, so a caller reads it again after each of them and otherwise
    /// sleeps until it instead of ticking on a fixed timer.
    pub fn next_deadline(&self, now_ms: u64) -> Option<u64> {
        if self.closed {
            return None;
        }
        let mut next: Option<u64> = None;
        let mut consider = |at: u64| next = Some(next.map_or(at, |next: u64| next.min(at)));
        // Received frames a drain left queued go on at the next tick.
        if self.session.has_ready() {
            consider(now_ms);
        }
        for (id, runtime) in &self.paths {
            // Strictly past the limit, as `check_liveness` compares.
            if let Some(at) = self.liveness_deadline(*id, runtime) {
                consider(at.saturating_add(1));
            }
            if let Some(at) = runtime.redial_at {
                consider(at);
            } else if self.established
                && runtime.state == TransportPathState::Failed
                && runtime.dialing_since.is_none()
            {
                // A packet handler can fail the path and return an error
                // without scheduling recovery. Wake the driver to select
                // a standby or arrange a re-dial before the grace expires.
                consider(now_ms);
            }
            if let Some(at) = self.probe_due_at(*id) {
                consider(at);
            }
        }
        if self.established {
            if self.ranked_ready_paths().is_empty() {
                consider(
                    self.last_authenticated_ms
                        .saturating_add(self.config.resume_grace_ms),
                );
            }
            if self.active.is_some() {
                if let Some(at) = self.session_deadline() {
                    consider(at);
                }
                if self
                    .queued
                    .front()
                    .is_some_and(|frame| self.session.has_room_for(frame.payload.len()))
                {
                    consider(now_ms);
                }
            }
            if self.better_candidate.is_some() {
                consider(now_ms.saturating_add(SWITCH_EVALUATE_MS));
            }
            // A new RTT may make another path the better one; rank them now,
            // as the fixed-interval tick did, not at the next probe.
            if self.ranking_stale {
                consider(now_ms);
            }
            // During a wake, another confirmed path may already be ready to
            // take over from an active one that has not answered: the next
            // tick switches to it, so that tick is due now (ADR-113).
            if let Some(active) = self.active
                && self
                    .paths
                    .get(&active)
                    .is_some_and(|runtime| runtime.wake_deadline.is_some())
                && self
                    .wake_answer(active, &self.ranked_ready_paths())
                    .is_some()
            {
                consider(now_ms);
            }
        }
        next.map(|at| at.max(now_ms))
    }

    fn send_probe(&mut self, path: PathId, now_ms: u64, effects: &mut Vec<Effect>) {
        let nonce = self.next_nonce;
        self.next_nonce += 1;
        if self
            .send_control(
                path,
                &Control::Ping {
                    nonce,
                    sent_ms: now_ms,
                },
                effects,
            )
            .is_ok()
            && let Some(runtime) = self.paths.get_mut(&path)
        {
            runtime.pending_ping = Some((nonce, now_ms));
            runtime.last_probe_ms = now_ms;
        }
    }

    /// Schedules and emits re-dials for failed paths of an established
    /// session, and ends the session once no path came back within the
    /// resume grace.
    fn schedule_redials(&mut self, now_ms: u64, effects: &mut Vec<Effect>) {
        if !self.established || self.closed {
            return;
        }
        let degraded = self.ranked_ready_paths().is_empty();
        if degraded
            && now_ms.saturating_sub(self.last_authenticated_ms) >= self.config.resume_grace_ms
        {
            self.end(effects, RESUME_GRACE_EXPIRED_REASON);
            return;
        }
        let cap = if degraded {
            self.config.redial_max_ms
        } else {
            self.config.standby_redial_max_ms
        };
        let initial = self.config.redial_initial_ms.max(1);
        let mut due = Vec::new();
        let ids: Vec<PathId> = self.paths.keys().copied().collect();
        for id in ids {
            let jitter = self.next_random();
            let Some(runtime) = self.paths.get_mut(&id) else {
                continue;
            };
            if runtime.state != TransportPathState::Failed || runtime.dialing_since.is_some() {
                continue;
            }
            let immediate_first = degraded
                && runtime.redial_attempts == 0
                && runtime.redial_at.is_none()
                && runtime
                    .last_redial_ms
                    .is_none_or(|prev| now_ms.saturating_sub(prev) >= STABLE_CONNECTION_MS);
            let delay = if immediate_first {
                0
            } else {
                backoff_delay(initial, cap, runtime.redial_attempts, jitter)
            };
            let at = match runtime.redial_at {
                Some(at) if runtime.redial_pinned => at,
                // Losing the last path pulls a slow standby re-dial forward.
                Some(at) => at.min(now_ms + delay),
                None => {
                    runtime.redial_attempts = runtime.redial_attempts.saturating_add(1);
                    now_ms + delay
                }
            };
            runtime.redial_at = Some(at);
            if at <= now_ms {
                runtime.redial_at = None;
                runtime.redial_pinned = false;
                runtime.dialing_since = Some(now_ms);
                runtime.last_redial_ms = Some(now_ms);
                runtime.state = TransportPathState::Probing;
                runtime.failure = None;
                due.push(id);
            }
        }
        if due.is_empty() {
            return;
        }
        for path in due {
            effects.push(Effect::Redial { path });
        }
        self.maybe_emit_status(effects, false, Some("re-dialing"), true);
    }

    fn next_random(&mut self) -> u64 {
        // xorshift64*: jitter only, never security.
        let mut x = self.rng;
        x ^= x >> 12;
        x ^= x << 25;
        x ^= x >> 27;
        self.rng = x;
        x.wrapping_mul(0x2545_f491_4f6c_dd1d)
    }

    fn check_liveness(&mut self, now_ms: u64, effects: &mut Vec<Effect>) {
        let dead: Vec<PathId> = self
            .paths
            .iter()
            .filter_map(|(id, runtime)| {
                self.liveness_deadline(*id, runtime)
                    .is_some_and(|deadline| now_ms > deadline)
                    .then_some(*id)
            })
            .collect();
        for path in &dead {
            self.fail_path(*path, "path stopped answering probes".into());
        }
        if !dead.is_empty() {
            self.recover(now_ms, effects);
            self.maybe_emit_status(effects, false, Some("active path timed out"), true);
        }
    }

    fn evaluate_active(&mut self, now_ms: u64, effects: &mut Vec<Effect>) {
        self.ranking_stale = false;
        let ordered = self.ranked_ready_paths();
        let Some(best) = ordered.first().copied() else {
            if self.active.is_some() {
                self.active = None;
                self.better_candidate = None;
                self.maybe_emit_status(effects, true, Some("no path is ready"), true);
            }
            return;
        };
        let Some(active) = self.active else {
            self.switch_to(best, now_ms, effects, "first ready path");
            return;
        };
        let active_is_usable = self.paths.get(&active).is_some_and(|runtime| {
            matches!(
                runtime.state,
                TransportPathState::Ready | TransportPathState::Active
            )
        });
        if !active_is_usable {
            self.switch_to(best, now_ms, effects, "active path is gone");
            return;
        }
        if let Some(answered) = self.wake_answer(active, &ordered) {
            // The active path has not answered its wake probe and another
            // path of the same or a better kind has: whichever answers first
            // carries the session (ADR-113). Unacknowledged frames move with
            // it, and the daemon drops any copy the old socket delivers late.
            self.better_candidate = None;
            self.switch_to(answered, now_ms, effects, "answered first after a wake");
            return;
        }
        if best == active {
            self.better_candidate = None;
            return;
        }
        if !self.is_better(best, active) {
            self.better_candidate = None;
            return;
        }
        let confirmations = match self.better_candidate {
            Some((candidate, count)) if candidate == best => count + 1,
            _ => 1,
        };
        if confirmations >= self.config.switch_confirmations.max(1) {
            self.better_candidate = None;
            self.switch_to(best, now_ms, effects, "better path recovered");
        } else {
            self.better_candidate = Some((best, confirmations));
        }
    }

    fn recover(&mut self, now_ms: u64, effects: &mut Vec<Effect>) {
        // The last path to fail may never have sent an Open. Retry on the
        // path that did, consuming the retry even if its socket cannot open.
        if self.pending_resume_retry.is_some()
            && self.session_state() == TransportSessionState::Offline
            && let Some(path) = self.pending_resume_retry.take()
            && let Some(runtime) = self.paths.get_mut(&path)
            && runtime.state == TransportPathState::Failed
        {
            runtime.state = TransportPathState::Probing;
            runtime.dialing_since = Some(now_ms);
            runtime.last_redial_ms = Some(now_ms);
            runtime.failure = None;
            effects.push(Effect::Redial { path });
        }
        let ordered = self.ranked_ready_paths();
        match ordered.first().copied() {
            Some(best) => {
                if self.active != Some(best) {
                    self.switch_to(best, now_ms, effects, "failover");
                }
            }
            None => {
                if self.active.is_some() {
                    self.active = None;
                    self.maybe_emit_status(effects, true, Some("all paths failed"), true);
                }
            }
        }
    }

    fn switch_to(&mut self, path: PathId, now_ms: u64, effects: &mut Vec<Effect>, reason: &str) {
        self.active = Some(path);
        #[cfg(feature = "native")]
        {
            self.relay_flight = self
                .paths
                .get(&path)
                .filter(|p| self.native_relay_pacing && p.spec.kind == TransportPathKind::Relay)
                .map(|p| Box::new(crate::server_session::Retransmit::native_relay(p.rtt_ms)));
        }
        for (id, runtime) in &mut self.paths {
            if runtime.state == TransportPathState::Ready {
                runtime.state = if *id == path {
                    TransportPathState::Active
                } else {
                    TransportPathState::Ready
                };
            } else if *id != path && runtime.state == TransportPathState::Active {
                runtime.state = TransportPathState::Ready;
            }
        }
        let mut probe_now = false;
        if let Some(runtime) = self.paths.get_mut(&path) {
            runtime.state = TransportPathState::Active;
            runtime.active_since_ms = now_ms;
            // A standby is pinged only every few seconds, so it may have died
            // since it last answered. One quiet for longer than an active
            // path may be must prove itself like a wake probe, instead of
            // being trusted for its whole timeout (ADR-127). Any packet on it
            // clears the deadline.
            let limit = self.config.path_timeout_for(runtime.spec.kind);
            let quiet = now_ms.saturating_sub(runtime.last_packet_ms);
            if quiet >= self.config.active_probe_after(runtime.spec.kind) {
                let deadline = now_ms + self.config.wake_probe_timeout_ms.min(limit);
                runtime.wake_deadline = Some(
                    runtime
                        .wake_deadline
                        .map_or(deadline, |current| current.min(deadline)),
                );
                probe_now = runtime.pending_ping.is_none();
            }
        }
        if probe_now {
            self.send_probe(path, now_ms, effects);
        }
        self.flush(now_ms, true, effects);
        self.maybe_emit_status(effects, true, Some(reason), true);
    }

    /// While `active` still owes an answer to a wake probe, the best ready
    /// path that does not: one that answered its own probe, or one that
    /// joined the session after the wake (a replacement socket the caller
    /// opened beside a socket that may have died while the device slept).
    /// Only a path of the same or a better kind qualifies, so a relay standby
    /// that answers a moment sooner never takes a LAN session.
    fn wake_answer(&self, active: PathId, ordered: &[PathId]) -> Option<PathId> {
        let current = self.paths.get(&active)?;
        current.wake_deadline?;
        let rank = current.spec.kind.rank();
        ordered.iter().copied().find(|candidate| {
            *candidate != active
                && self.paths.get(candidate).is_some_and(|runtime| {
                    runtime.wake_deadline.is_none()
                        && runtime.confirmed
                        && runtime.spec.kind.rank() <= rank
                })
        })
    }

    fn is_better(&self, candidate: PathId, active: PathId) -> bool {
        let Some(candidate) = self.paths.get(&candidate) else {
            return false;
        };
        let Some(active) = self.paths.get(&active) else {
            return false;
        };
        let ordering = candidate.spec.kind.rank().cmp(&active.spec.kind.rank());
        match ordering {
            std::cmp::Ordering::Less => true,
            std::cmp::Ordering::Greater => false,
            std::cmp::Ordering::Equal => match (candidate.rtt_ms, active.rtt_ms) {
                (Some(better), Some(current)) => {
                    better.saturating_add(self.config.switch_margin_ms) < current
                }
                (Some(_), None) => true,
                _ => false,
            },
        }
    }

    fn ranked_ready_paths(&self) -> Vec<PathId> {
        let mut ready: Vec<PathId> = self
            .paths
            .iter()
            .filter(|(_, runtime)| {
                matches!(
                    runtime.state,
                    TransportPathState::Ready | TransportPathState::Active
                )
            })
            .map(|(id, _)| *id)
            .collect();
        ready.sort_by_key(|id| {
            let runtime = &self.paths[id];
            (
                runtime.spec.kind.rank(),
                runtime.rtt_ms.unwrap_or(u32::MAX),
                *id,
            )
        });
        ready
    }

    fn ready_paths(&self) -> Vec<PathId> {
        self.paths
            .iter()
            .filter(|(_, runtime)| {
                matches!(
                    runtime.state,
                    TransportPathState::Ready | TransportPathState::Active
                )
            })
            .map(|(id, _)| *id)
            .collect()
    }

    fn fail_path(&mut self, path: PathId, reason: String) {
        if let Some(runtime) = self.paths.get_mut(&path) {
            if runtime.state == TransportPathState::Disabled {
                return;
            }
            if let Some(since) = runtime.ready_since_ms
                && runtime.last_packet_ms.saturating_sub(since) >= STABLE_CONNECTION_MS
            {
                runtime.redial_attempts = 0;
                runtime.last_redial_ms = None;
            }
            runtime.ready_since_ms = None;
            runtime.state = TransportPathState::Failed;
            runtime.channel = None;
            runtime.handshake = None;
            runtime.pending_ping = None;
            runtime.dialing_since = None;
            runtime.wake_deadline = None;
            runtime.awaiting_welcome = false;
            runtime.failure = Some(reason);
        }
        if self.active == Some(path) {
            self.active = None;
        }
    }

    // ------------------------------------------------------------------
    // Status
    // ------------------------------------------------------------------

    fn build_status(&self, switched: bool, detail: Option<&str>) -> TransportStatus {
        let candidates: Vec<TransportPathStatus> = self
            .paths
            .iter()
            .map(|(id, runtime)| {
                let state = if self.active == Some(*id) {
                    TransportPathState::Active
                } else {
                    runtime.state
                };
                TransportPathStatus {
                    kind: runtime.spec.kind,
                    endpoint: runtime.spec.endpoint.clone(),
                    state,
                    rtt_ms: runtime.rtt_ms,
                    encrypted: true,
                }
            })
            .collect();
        let active = self.active.and_then(|id| {
            self.paths.get(&id).map(|runtime| TransportPathStatus {
                kind: runtime.spec.kind,
                endpoint: runtime.spec.endpoint.clone(),
                state: TransportPathState::Active,
                rtt_ms: runtime.rtt_ms,
                encrypted: true,
            })
        });
        TransportStatus {
            session_id: hex::encode(self.config.session_id),
            state: self.session_state(),
            active,
            candidates,
            switched,
            detail: detail.map(ToOwned::to_owned),
            updated_at: Utc::now(),
        }
    }

    fn session_state(&self) -> TransportSessionState {
        if self.closed {
            return TransportSessionState::Offline;
        }
        if self.established {
            if self.active.is_some() {
                TransportSessionState::Online
            } else {
                TransportSessionState::Degraded
            }
        } else if !self.paths.is_empty()
            && self.paths.values().all(|runtime| {
                matches!(
                    runtime.state,
                    TransportPathState::Failed | TransportPathState::Disabled
                )
            })
        {
            TransportSessionState::Offline
        } else {
            TransportSessionState::Connecting
        }
    }

    fn maybe_emit_status(
        &mut self,
        effects: &mut Vec<Effect>,
        switched: bool,
        detail: Option<&str>,
        force: bool,
    ) {
        let status = self.build_status(switched, detail);
        let key = status_key(&status);
        if !force && key == self.last_status_key {
            return;
        }
        self.last_status_key = key;
        effects.push(Effect::Status(status));
    }
}

/// Half-jittered exponential backoff: `initial * 2^attempt`, capped, then a
/// random point in its upper half.
fn backoff_delay(initial: u64, cap: u64, attempt: u32, random: u64) -> u64 {
    let nominal = initial
        .saturating_mul(1u64 << attempt.min(20))
        .min(cap.max(initial));
    let half = nominal / 2;
    half + random % (nominal - half + 1)
}

fn seed_from(session_id: &SessionId) -> u64 {
    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    for chunk in session_id.chunks(8) {
        let mut bytes = [0u8; 8];
        bytes[..chunk.len()].copy_from_slice(chunk);
        seed ^= u64::from_le_bytes(bytes);
        seed = seed.rotate_left(29).wrapping_mul(0xbf58_476d_1ce4_e5b9);
    }
    if seed == 0 { 1 } else { seed }
}

fn status_key(status: &TransportStatus) -> String {
    let mut key = format!(
        "{:?}|{:?}|{}|",
        status.state, status.active, status.switched
    );
    for candidate in &status.candidates {
        key.push_str(&format!(
            "{:?}:{:?}:{:?}:{};",
            candidate.kind, candidate.state, candidate.rtt_ms, candidate.endpoint
        ));
    }
    key
}

/// Engine failures. Most are path-local; the engine stays usable.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum EngineError {
    /// Handshake or record failure.
    #[error(transparent)]
    Noise(#[from] NoiseError),
    /// Session-layer failure.
    #[error(transparent)]
    Session(#[from] SessionError),
    /// Framing failure.
    #[error(transparent)]
    Wire(#[from] WireError),
    /// No such path.
    #[error("unknown path {0}")]
    UnknownPath(PathId),
    /// The engine was closed.
    #[error("the transport session is closed")]
    Closed,
    /// An invariant was violated.
    #[error("transport protocol violation: {0}")]
    Protocol(&'static str),
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::keys::KEY_LEN;
    use crate::wire::SESSION_ID_LEN;
    use rein_protocol::TransportPathKind;

    #[test]
    fn path_preference_uses_rank_then_rtt() {
        let daemon = DeviceIdentity::generate().unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let mut engine = TransportEngine::new(EngineConfig::new(
            [1u8; SESSION_ID_LEN],
            identity,
            daemon.public().noise_public,
        ))
        .unwrap();
        let direct = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "127.0.0.1:1".into(),
        });
        let relay = engine.add_path(PathSpec {
            kind: TransportPathKind::Relay,
            endpoint: "relay".into(),
        });
        assert_ne!(direct, relay);
    }

    #[cfg(feature = "native")]
    #[test]
    fn native_relay_probes_without_duplicating_a_slow_upload() {
        let mut engine = TransportEngine::new(EngineConfig::new(
            [1u8; SESSION_ID_LEN],
            DeviceIdentity::generate().unwrap(),
            DeviceIdentity::generate().unwrap().public().noise_public,
        ))
        .unwrap();
        let relay = engine.add_path(PathSpec {
            kind: TransportPathKind::Relay,
            endpoint: "relay".into(),
        });
        engine.seed_path_rtt(relay, 1_500);
        engine.enable_native_relay_pacing();
        engine.switch_to(relay, 0, &mut Vec::new(), "test");
        engine
            .session
            .enqueue(AppFrame::binary(vec![7; 128 * 1024]), 0)
            .unwrap();
        let mut now = 0;
        let mut bytes = 0;
        while engine.session.unacked_records() > 0 {
            let (flight, _) = engine.outgoing_batch(now, false);
            assert!(!flight.is_empty());
            let len = flight.iter().map(|r| r.payload.len()).sum::<usize>();
            assert!(len <= 64 * 1024);
            bytes += len;
            // 64 kbit/s and 1.5 s RTT. Each expired timer can only
            // produce a small Ping while the record is still in transit.
            let arrives = now + (len as u64).div_ceil(8) + 1_500;
            while let Some(at) = engine.session_deadline().filter(|at| *at < arrives) {
                let (repeated, probe) = engine.outgoing_batch(at, false);
                assert!(repeated.is_empty());
                assert!(matches!(probe, Some(Control::Ping { .. })));
                assert!(engine.session_deadline().unwrap() > at);
            }
            now = arrives;
            engine.apply_peer_ack(flight.last().unwrap().seq, now);
        }
        assert_eq!(bytes, 128 * 1024);
        assert_eq!(engine.session.retransmits(), 0);
        assert_eq!(engine.session_deadline(), None);
    }

    #[test]
    fn all_zero_daemon_key_is_rejected() {
        let identity = DeviceIdentity::generate().unwrap();
        let error = TransportEngine::new(EngineConfig::new(
            [0u8; SESSION_ID_LEN],
            identity,
            [0u8; KEY_LEN],
        ))
        .unwrap_err();
        assert!(matches!(error, EngineError::Protocol(_)));
    }

    #[test]
    fn a_resumed_engine_never_sends_the_pairing_psk() {
        // M1: a resume ticket proves the daemon already allowlisted this
        // device. Even if a one-time secret is still configured, the handshake
        // must be plain `IK`, because the daemon selects the pattern per
        // device and only a device without an entry may present a PSK.
        let daemon = DeviceIdentity::generate().unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let session = [2u8; SESSION_ID_LEN];
        let mut config = EngineConfig::new(session, identity, daemon.public().noise_public);
        config.psk = Some([9u8; KEY_LEN]);
        config.resume = Some(ResumeTicket {
            session_id: session,
            token: [3u8; TOKEN_LEN],
        });
        let mut engine = TransportEngine::new(config).unwrap();
        let path = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "127.0.0.1:1".into(),
        });
        let effects = engine.on_path_open(path, 0).unwrap();
        let packet = effects
            .into_iter()
            .find_map(|effect| match effect {
                Effect::Send { packet, .. } => Some(packet),
                _ => None,
            })
            .expect("the engine sends handshake message 1");
        let packet = Packet::decode(&packet).unwrap();
        assert_eq!(packet.kind, PacketKind::Handshake);
        let mut responder = Handshake::start_responder(&HandshakeConfig {
            session_id: &session,
            local_static: daemon.noise_secret(),
            remote_static: None,
            psk: None,
        })
        .unwrap();
        responder
            .read(&packet.body)
            .expect("a resumed handshake message 1 must be readable as plain IK");
    }

    #[test]
    fn busy_and_an_unknown_refusal_keep_distinct_retryable_reasons() {
        // A pre-Busy engine takes the unknown-byte branch for byte 7.
        // A newer engine must also understand the old daemon's byte 3.
        for (code, expected) in [
            (7, "daemon is busy"),
            (255, "peer rejected the path"),
            (3, "handshake failed"),
        ] {
            let session = [4; SESSION_ID_LEN];
            let mut engine = TransportEngine::new(EngineConfig::new(
                session,
                DeviceIdentity::generate().unwrap(),
                DeviceIdentity::generate().unwrap().public().noise_public,
            ))
            .unwrap();
            let path = engine.add_path(PathSpec {
                kind: TransportPathKind::Direct,
                endpoint: "127.0.0.1:1".into(),
            });
            engine.on_path_open(path, 0).unwrap();
            let packet = Packet {
                kind: PacketKind::Reject,
                session_id: session,
                body: vec![code],
            }
            .encode();
            let effects = engine.on_packet(path, &packet, 1).unwrap();
            assert!(
                effects.iter().any(
                    |effect| matches!(effect, Effect::Closed { reason } if reason == expected)
                )
            );
        }
    }

    #[test]
    fn a_not_paired_reject_restarts_the_path_once_with_the_psk() {
        // The plain `IK` is refused as unpaired; the engine restarts that
        // path's handshake once, now mixing in the secret, and never twice.
        let daemon = DeviceIdentity::generate().unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let session = [4u8; SESSION_ID_LEN];
        let psk = [7u8; TOKEN_LEN];
        let mut config = EngineConfig::new(session, identity, daemon.public().noise_public);
        config.psk = Some(psk);
        let mut engine = TransportEngine::new(config).unwrap();
        let path = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "127.0.0.1:1".into(),
        });
        let message_one = |effects: Vec<Effect>| {
            let packet = effects
                .into_iter()
                .find_map(|effect| match effect {
                    Effect::Send { packet, .. } => Some(packet),
                    _ => None,
                })
                .expect("the engine sends handshake message 1");
            Packet::decode(&packet).unwrap().body
        };
        let read_as_daemon = |body: &[u8], psk: Option<&[u8; TOKEN_LEN]>| {
            Handshake::start_responder(&HandshakeConfig {
                session_id: &session,
                local_static: daemon.noise_secret(),
                remote_static: None,
                psk,
            })
            .unwrap()
            .read(body)
        };
        let first = message_one(engine.on_path_open(path, 0).unwrap());
        assert!(
            read_as_daemon(&first, None).is_ok(),
            "first attempt is plain IK"
        );

        let reject = Packet {
            kind: PacketKind::Reject,
            session_id: session,
            body: vec![RejectReason::NotPaired as u8],
        }
        .encode();
        let second = message_one(engine.on_packet(path, &reject, 10).unwrap());
        assert!(
            read_as_daemon(&second, Some(&psk)).is_ok(),
            "the retry must be IKpsk2 with the configured secret"
        );
        assert!(
            read_as_daemon(&second, None).is_err(),
            "the retry must not be readable as plain IK"
        );

        // A second NotPaired is final: the path fails instead of looping.
        let effects = engine.on_packet(path, &reject, 20).unwrap();
        assert!(
            effects.iter().all(|effect| !matches!(
                effect,
                Effect::Send { packet, .. }
                    if Packet::decode(packet).map(|p| p.kind) == Ok(PacketKind::Handshake)
            )),
            "a second reject must not trigger another handshake"
        );
    }

    #[test]
    fn redial_backoff_is_half_jittered_and_capped() {
        for attempt in 0..12 {
            let nominal = (250u64 << attempt).min(5_000);
            for random in [0u64, 1, 7, 12_345, u64::MAX] {
                let delay = backoff_delay(250, 5_000, attempt, random);
                assert!(
                    delay >= nominal / 2 && delay <= nominal,
                    "{attempt}: {delay}"
                );
            }
        }
        assert!(backoff_delay(250, 5_000, 63, 3) <= 5_000);
    }

    #[test]
    fn a_ticketless_path_is_not_re_dialed_before_the_first_welcome() {
        // Before a session exists the caller owns the retry (with its own
        // backoff and status), so the engine reports offline instead.
        let daemon = DeviceIdentity::generate().unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let mut engine = TransportEngine::new(EngineConfig::new(
            [5u8; SESSION_ID_LEN],
            identity,
            daemon.public().noise_public,
        ))
        .unwrap();
        let path = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "127.0.0.1:1".into(),
        });
        engine.on_path_open(path, 0).unwrap();
        let mut effects = engine.on_path_closed(path, 10);
        for now in (10..30_000).step_by(50) {
            effects.extend(engine.tick(now));
            effects.extend(engine.redial_now(now));
        }
        assert!(
            effects
                .iter()
                .all(|effect| !matches!(effect, Effect::Redial { .. }))
        );
        assert_eq!(engine.status().state, TransportSessionState::Offline);
    }

    #[test]
    fn a_handshake_that_never_answers_fails_its_path() {
        let daemon = DeviceIdentity::generate().unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let mut engine = TransportEngine::new(EngineConfig::new(
            [6u8; SESSION_ID_LEN],
            identity,
            daemon.public().noise_public,
        ))
        .unwrap();
        let path = engine.add_path(PathSpec {
            kind: TransportPathKind::Relay,
            endpoint: "relay".into(),
        });
        engine.on_path_open(path, 1_000).unwrap();
        engine.tick(10_900);
        assert_eq!(engine.path_state(path), Some(TransportPathState::Probing));
        engine.tick(11_100);
        assert_eq!(engine.path_state(path), Some(TransportPathState::Failed));
    }

    #[test]
    fn slow_welcome_cannot_rewind_established_client_receive_position() {
        delayed_welcome_during_upload(false);
    }

    #[test]
    fn a_welcome_that_replaces_a_failed_path_replays_each_fragment_once() {
        delayed_welcome_during_upload(true);
    }

    fn delayed_welcome_during_upload(fail_active: bool) {
        use crate::wire::encode_handshake_welcome;
        let daemon = DeviceIdentity::generate().unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let session = [7u8; SESSION_ID_LEN];
        let mut engine = TransportEngine::new(EngineConfig::new(
            session,
            identity.clone(),
            daemon.public().noise_public,
        ))
        .unwrap();
        let path_a = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        let path_b = engine.add_path(PathSpec {
            kind: TransportPathKind::Relay,
            endpoint: "relay".into(),
        });
        // Establish path A and advance client's receive position to 3 via two
        // delivered records.
        let mut srv_a = Handshake::start_responder(&HandshakeConfig {
            session_id: &session,
            local_static: daemon.noise_secret(),
            remote_static: None,
            psk: None,
        })
        .unwrap();
        let msg1_a = engine
            .on_path_open(path_a, 0)
            .unwrap()
            .into_iter()
            .find_map(|e| match e {
                Effect::Send { packet, .. } => Some(Packet::decode(&packet).unwrap().body),
                _ => None,
            })
            .unwrap();
        srv_a.read_payload(&msg1_a).unwrap();
        let welcome_a = encode_handshake_welcome(
            &Control::Welcome {
                token: [3u8; TOKEN_LEN],
                recv_next: 1,
                send_next: 1,
            },
            0,
            0,
        );
        let msg2_a = srv_a.write_reply(&welcome_a).unwrap().unwrap();
        let mut srv_ch_a = srv_a.into_channel(RekeyLimits::default()).unwrap();
        engine
            .on_packet(
                path_a,
                &Packet {
                    kind: PacketKind::Handshake,
                    session_id: session,
                    body: msg2_a,
                }
                .encode(),
                10,
            )
            .unwrap();

        // Start path B's handshake early so its Welcome carries stale send_next=1.
        let mut srv_b = Handshake::start_responder(&HandshakeConfig {
            session_id: &session,
            local_static: daemon.noise_secret(),
            remote_static: None,
            psk: None,
        })
        .unwrap();
        let msg1_b = engine
            .on_path_open(path_b, 15)
            .unwrap()
            .into_iter()
            .find_map(|e| match e {
                Effect::Send { packet, .. } => Some(Packet::decode(&packet).unwrap().body),
                _ => None,
            })
            .unwrap();
        srv_b.read_payload(&msg1_b).unwrap();
        let stale_welcome_b = encode_handshake_welcome(
            &Control::Welcome {
                token: [3u8; TOKEN_LEN],
                recv_next: 1,
                send_next: 1,
            },
            0,
            0,
        );
        let msg2_b = srv_b.write_reply(&stale_welcome_b).unwrap().unwrap();

        // Deliver two server records on path A -> client recv_next advances to 3.
        for seq in 1..=2u64 {
            let rec = Record {
                kind: RecordKind::Data,
                binary: false,
                compressed: false,
                inflates: false,
                msg_id: seq,
                frag_index: 0,
                frag_last: true,
                seq,
                ack: 0,
                ack_bits: 0,
                payload: format!("ev-{seq}").into_bytes(),
            };
            let pkt = Packet {
                kind: PacketKind::Record,
                session_id: session,
                body: srv_ch_a.seal(&rec.encode_plaintext().unwrap()).unwrap(),
            }
            .encode();
            engine.on_packet(path_a, &pkt, 20 + seq * 5).unwrap();
        }
        assert_eq!(engine.session.recv_next(), 3);

        // A fully grown browser upload on a fast direct path.
        for _ in 0..16 {
            engine
                .send(AppFrame::binary(vec![7; 32 * 1024 + 16]), 35)
                .unwrap();
        }
        let fragments = engine.session.unacked_records() as u64;
        assert_eq!(fragments, 16);
        if fail_active {
            engine.on_path_closed(path_a, 40);
        }
        // Now path B's delayed Welcome(send_next=1) arrives: it must NOT rewind recv_next!
        engine
            .on_packet(
                path_b,
                &Packet {
                    kind: PacketKind::Handshake,
                    session_id: session,
                    body: msg2_b,
                }
                .encode(),
                50,
            )
            .unwrap();
        assert_eq!(
            engine.session.recv_next(),
            3,
            "slow Welcome on an established session must not rewind client recv_next"
        );
        if fail_active {
            assert_eq!(engine.active_path(), Some(path_b));
            // Two framed chunks do not fit in 64 KiB. Each acknowledgement
            // admits the next chunk even before the old path's retry timer.
            assert_eq!(engine.session.retransmits(), 1);
            for seq in 1..=fragments {
                assert!(engine.session_deadline().unwrap() > 50);
                assert!(engine.outgoing_batch(50, false).0.is_empty());
                engine.apply_peer_ack(seq, 50);
                let (batch, _) = engine.outgoing_batch(50, false);
                if seq < fragments {
                    assert_eq!(batch.len(), 1);
                    assert_eq!(batch[0].seq, seq + 1);
                } else {
                    assert!(batch.is_empty());
                }
            }
            assert_eq!(engine.session.retransmits(), fragments);
        } else {
            assert_eq!(engine.active_path(), Some(path_a));
            assert_eq!(engine.session.retransmits(), 0);
            engine.on_path_closed(path_b, 55);
            assert_eq!(engine.session.retransmits(), 0);
        }
    }

    #[test]
    fn a_burst_of_compressed_frames_behind_a_gap_is_inflated_a_budget_per_tick() {
        use crate::session::MAX_DRAIN_BYTES;
        use crate::wire::encode_handshake_welcome;
        let daemon = DeviceIdentity::generate().unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let session = [12u8; SESSION_ID_LEN];
        let mut engine = TransportEngine::new(EngineConfig::new(
            session,
            identity,
            daemon.public().noise_public,
        ))
        .unwrap();
        let path = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        let mut responder = Handshake::start_responder(&HandshakeConfig {
            session_id: &session,
            local_static: daemon.noise_secret(),
            remote_static: None,
            psk: None,
        })
        .unwrap();
        let msg1 = engine
            .on_path_open(path, 0)
            .unwrap()
            .into_iter()
            .find_map(|e| match e {
                Effect::Send { packet, .. } => Some(Packet::decode(&packet).unwrap().body),
                _ => None,
            })
            .unwrap();
        responder.read_payload(&msg1).unwrap();
        let welcome = encode_handshake_welcome(
            &Control::Welcome {
                token: [4u8; TOKEN_LEN],
                recv_next: 1,
                send_next: 1,
            },
            0,
            0,
        );
        let msg2 = responder.write_reply(&welcome).unwrap().unwrap();
        let mut channel = responder.into_channel(RekeyLimits::default()).unwrap();
        // The frames the engine hands on, and the highest cumulative ACK it
        // sends the daemon (every record it seals carries one).
        fn frames_of(
            effects: Vec<Effect>,
            channel: &mut crate::noise::SecureChannel,
            acked: &mut u64,
        ) -> Vec<AppFrame> {
            let mut frames = Vec::new();
            for effect in effects {
                match effect {
                    Effect::Frame(frame) => frames.push(frame),
                    Effect::Send { packet, .. } => {
                        let packet = Packet::decode(&packet).unwrap();
                        if packet.kind != PacketKind::Record {
                            continue;
                        }
                        let plain = channel.open(&packet.body).unwrap();
                        let record = Record::decode_plaintext(&plain).unwrap();
                        *acked = (*acked).max(record.ack);
                    }
                    _ => {}
                }
            }
            frames
        }
        let mut acked = 0u64;
        let effects = engine
            .on_packet(
                path,
                &Packet {
                    kind: PacketKind::Handshake,
                    session_id: session,
                    body: msg2,
                }
                .encode(),
                10,
            )
            .unwrap();
        assert!(frames_of(effects, &mut channel, &mut acked).is_empty());

        // Twenty frames that each inflate to just under the frame limit,
        // sealed so that seq 1 arrives last: the rest wait behind the gap.
        const FRAMES: u64 = 20;
        let len = crate::DEFAULT_MAX_FRAME_BYTES - 64;
        let mut delivered = Vec::new();
        for seq in (2..=FRAMES).chain([1]) {
            let mut plain = format!("{seq:06}").into_bytes();
            plain.resize(len, b'x');
            let record = Record {
                kind: RecordKind::Data,
                binary: false,
                compressed: true,
                inflates: false,
                msg_id: seq,
                frag_index: 0,
                frag_last: true,
                seq,
                ack: 0,
                ack_bits: 0,
                payload: miniz_oxide::deflate::compress_to_vec(&plain, 1),
            };
            let packet = Packet {
                kind: PacketKind::Record,
                session_id: session,
                body: channel.seal(&record.encode_plaintext().unwrap()).unwrap(),
            }
            .encode();
            let effects = engine.on_packet(path, &packet, 20).unwrap();
            delivered.extend(frames_of(effects, &mut channel, &mut acked));
        }
        let bound = MAX_DRAIN_BYTES + crate::DEFAULT_MAX_FRAME_BYTES;
        let bytes = |frames: &[AppFrame]| frames.iter().map(|f| f.payload.len()).sum::<usize>();
        assert!(bytes(&delivered) <= bound, "{}", bytes(&delivered));
        assert!((delivered.len() as u64) < FRAMES);

        // The rest go on at the next ticks, which are due at once. The ticks
        // are an ACK delay apart, so each one may acknowledge: an early tick
        // acknowledges part of the burst, and a later drain must ask for
        // another ACK rather than leave the rest for unrelated traffic.
        let ack_delay = engine.config.ack_delay_ms;
        let mut now = 20 + ack_delay;
        let mut ticks = 0;
        while (delivered.len() as u64) < FRAMES {
            assert!(
                engine.next_deadline(now).is_some_and(|at| at <= now),
                "a tick is due now"
            );
            let frames = frames_of(engine.tick(now), &mut channel, &mut acked);
            assert!(!frames.is_empty());
            assert!(bytes(&frames) <= bound, "{}", bytes(&frames));
            delivered.extend(frames);
            ticks += 1;
            if (delivered.len() as u64) < FRAMES {
                assert!(acked < FRAMES, "acknowledged before delivery");
            }
            now += ack_delay;
        }
        assert!(ticks > 1, "the burst took several ticks");
        assert!(!engine.session.has_ready());
        for (index, frame) in delivered.iter().enumerate() {
            assert_eq!(frame.payload.len(), len);
            assert_eq!(&frame.payload[..6], format!("{:06}", index + 1).as_bytes());
        }
        // The last drain's ACK is due within one more ACK delay at most.
        let effects = engine.tick(now);
        assert!(frames_of(effects, &mut channel, &mut acked).is_empty());
        assert_eq!(acked, FRAMES, "the whole burst is acknowledged");
    }

    #[test]
    fn flapping_peer_keeps_redial_backoff_until_stable() {
        use crate::wire::encode_handshake_welcome;
        let daemon = DeviceIdentity::generate().unwrap();
        let identity = DeviceIdentity::generate().unwrap();
        let session = [8u8; SESSION_ID_LEN];
        let mut engine = TransportEngine::new(EngineConfig::new(
            session,
            identity,
            daemon.public().noise_public,
        ))
        .unwrap();
        let path = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });

        // Helper: complete a 1-RTT handshake and deliver one Data record.
        let complete_and_deliver_one = |engine: &mut TransportEngine, now: u64, seq: u64| {
            let mut srv = Handshake::start_responder(&HandshakeConfig {
                session_id: &session,
                local_static: daemon.noise_secret(),
                remote_static: None,
                psk: None,
            })
            .unwrap();
            let msg1 = engine
                .on_path_open(path, now)
                .unwrap()
                .into_iter()
                .find_map(|e| match e {
                    Effect::Send { packet, .. } => Some(Packet::decode(&packet).unwrap().body),
                    _ => None,
                })
                .unwrap();
            srv.read_payload(&msg1).unwrap();
            let welcome = encode_handshake_welcome(
                &Control::Welcome {
                    token: [4u8; TOKEN_LEN],
                    recv_next: 1,
                    send_next: seq,
                },
                0,
                0,
            );
            let msg2 = srv.write_reply(&welcome).unwrap().unwrap();
            let mut ch = srv.into_channel(RekeyLimits::default()).unwrap();
            engine
                .on_packet(
                    path,
                    &Packet {
                        kind: PacketKind::Handshake,
                        session_id: session,
                        body: msg2,
                    }
                    .encode(),
                    now + 5,
                )
                .unwrap();
            let rec = Record {
                kind: RecordKind::Data,
                binary: false,
                compressed: false,
                inflates: false,
                msg_id: seq,
                frag_index: 0,
                frag_last: true,
                seq,
                ack: 0,
                ack_bits: 0,
                payload: b"blip".to_vec(),
            };
            let pkt = Packet {
                kind: PacketKind::Record,
                session_id: session,
                body: ch.seal(&rec.encode_plaintext().unwrap()).unwrap(),
            }
            .encode();
            engine.on_packet(path, &pkt, now + 10).unwrap();
        };

        // Initial connect, then first drop gets an immediate redial (delay 0).
        complete_and_deliver_one(&mut engine, 0, 1);
        let drop1 = engine.on_path_closed(path, 20);
        assert!(
            drop1
                .iter()
                .any(|e| matches!(e, Effect::Redial { path: p } if *p == path)),
            "first drop on a fresh path redials immediately"
        );

        // Flapping cycle 1: reconnects, delivers 1 Data frame, drops 20 ms later.
        // Because uptime < STABLE_CONNECTION_MS, backoff MUST apply (no immediate redial).
        complete_and_deliver_one(&mut engine, 25, 2);
        let drop2 = engine.on_path_closed(path, 45);
        assert!(
            !drop2.iter().any(|e| matches!(e, Effect::Redial { .. })),
            "flapping peer must not get immediate redial after only 20 ms uptime"
        );
        let wait1 = engine.next_deadline(45).unwrap() - 45;
        assert!(
            wait1 >= 125,
            "expected first backoff >= 125 ms, got {wait1}"
        );

        // Wait until redial fires, flap again: backoff must keep growing.
        let t2 = 45 + wait1;
        let _ = engine.tick(t2);
        complete_and_deliver_one(&mut engine, t2, 3);
        let drop3 = engine.on_path_closed(path, t2 + 20);
        assert!(!drop3.iter().any(|e| matches!(e, Effect::Redial { .. })));
        let wait2 = engine.next_deadline(t2 + 20).unwrap() - (t2 + 20);
        assert!(
            wait2 >= 250,
            "expected second flapping backoff >= 250 ms, got {wait2}"
        );

        // Now stay up past STABLE_CONNECTION_MS, then drop: immediate redial returns!
        let t3 = t2 + 20 + wait2;
        let _ = engine.tick(t3);
        complete_and_deliver_one(&mut engine, t3, 4);
        let drop_stable = engine.on_path_closed(path, t3 + STABLE_CONNECTION_MS + 100);
        assert!(
            drop_stable
                .iter()
                .any(|e| matches!(e, Effect::Redial { path: p } if *p == path)),
            "after staying up >= STABLE_CONNECTION_MS, a drop redials immediately again"
        );
    }

    #[test]
    fn established_engine_rejects_conflicting_welcome_without_disrupting_active_path() {
        let daemon = DeviceIdentity::generate().unwrap();
        let client = DeviceIdentity::generate().unwrap();
        let session = [0x99u8; SESSION_ID_LEN];
        let mut engine = TransportEngine::new(EngineConfig::new(
            session,
            client,
            daemon.public().noise_public,
        ))
        .unwrap();
        let pa = engine.add_path(PathSpec {
            kind: TransportPathKind::Direct,
            endpoint: "direct".into(),
        });
        let pb = engine.add_path(PathSpec {
            kind: TransportPathKind::Relay,
            endpoint: "relay".into(),
        });
        let extract_msg1 = |effects: Vec<Effect>| -> Vec<u8> {
            effects
                .into_iter()
                .find_map(|e| match e {
                    Effect::Send { packet, .. } => Some(Packet::decode(&packet).unwrap().body),
                    _ => None,
                })
                .expect("msg1")
        };
        let msg1_a = extract_msg1(engine.on_path_open(pa, 0).unwrap());
        let msg1_b = extract_msg1(engine.on_path_open(pb, 0).unwrap());

        let token_a = [0xAAu8; TOKEN_LEN];
        let token_b = [0xBBu8; TOKEN_LEN];

        // Path A completes with token_a and establishes the engine.
        let mut hs_a = Handshake::start_responder(&HandshakeConfig {
            session_id: &session,
            local_static: daemon.noise_secret(),
            remote_static: None,
            psk: None,
        })
        .unwrap();
        let _ = hs_a.read_payload(&msg1_a).unwrap();
        let welcome_a = crate::wire::encode_handshake_welcome(
            &Control::Welcome {
                token: token_a,
                recv_next: 1,
                send_next: 1,
            },
            0,
            0,
        );
        let msg2_a = hs_a.write_reply(&welcome_a).unwrap().unwrap();
        let _ = engine
            .on_packet(
                pa,
                &Packet {
                    kind: PacketKind::Handshake,
                    session_id: session,
                    body: msg2_a,
                }
                .encode(),
                10,
            )
            .unwrap();
        assert_eq!(engine.ticket().map(|t| t.token), Some(token_a));
        assert_eq!(engine.active_path(), Some(pa));

        engine.send(AppFrame::text("pending"), 12).unwrap();
        // A conflicting ticket must fail only B. Neither its position
        // nor its header acknowledgement can retire the pending request.
        let mut hs_b = Handshake::start_responder(&HandshakeConfig {
            session_id: &session,
            local_static: daemon.noise_secret(),
            remote_static: None,
            psk: None,
        })
        .unwrap();
        let _ = hs_b.read_payload(&msg1_b).unwrap();
        let welcome_b = crate::wire::encode_handshake_welcome(
            &Control::Welcome {
                token: token_b,
                recv_next: 2,
                send_next: 1,
            },
            1,
            0,
        );
        let msg2_b = hs_b.write_reply(&welcome_b).unwrap().unwrap();
        let effects_b = engine
            .on_packet(
                pb,
                &Packet {
                    kind: PacketKind::Handshake,
                    session_id: session,
                    body: msg2_b,
                }
                .encode(),
                15,
            )
            .unwrap();
        assert!(
            !effects_b.iter().any(|e| matches!(e, Effect::Closed { .. })),
            "conflicting Welcome on path B must never close the session"
        );
        assert!(
            !effects_b
                .iter()
                .any(|e| matches!(e, Effect::Send { path, .. } if *path == pb)),
            "rejected path B must not emit a proof Ack"
        );
        assert_eq!(engine.ticket().map(|t| t.token), Some(token_a));
        assert_eq!(engine.active_path(), Some(pa));
        assert_eq!(engine.session.unacked_records(), 1);
        assert_eq!(engine.path_state(pb), Some(TransportPathState::Failed));
    }
}
