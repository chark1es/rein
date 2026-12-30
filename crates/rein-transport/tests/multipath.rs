//! Multipath behavior driven through the real client engine.
//!
//! A small in-memory peer plays the daemon: it runs the same `ServerPath` and
//! `ServerSession` types the daemon uses, so these tests exercise path probing,
//! failover, hysteresis and resume without opening sockets or reading a clock.

use std::collections::{HashMap, HashSet, VecDeque};

use rein_protocol::TransportPathKind;
use rein_protocol::{TransportPathState, TransportSessionState};
use rein_transport::engine::{
    Effect, EngineConfig, PathId, PathSpec, RELAY_RESTARTING_DETAIL, RESUME_GRACE_EXPIRED_REASON,
    SESSION_EXPIRED_REASON, TransportEngine,
};
use rein_transport::keys::DeviceIdentity;
use rein_transport::noise::RekeyLimits;
use rein_transport::server_session::{
    PairingPolicy, ServerHandshakeStep, ServerPath, ServerSession,
};
use rein_transport::session::{AppFrame, Incoming, IncomingKind};
use rein_transport::wire::{
    Control, Packet, PacketKind, Record, RecordKind, SESSION_ID_LEN, TOKEN_LEN,
};

const CLIENT_SESSION: [u8; SESSION_ID_LEN] = [7u8; SESSION_ID_LEN];
const DAEMON_TOKEN: [u8; TOKEN_LEN] = [0xa5u8; TOKEN_LEN];

struct Peer {
    identity: DeviceIdentity,
    policy: PairingPolicy,
    session_id: [u8; SESSION_ID_LEN],
    session: Option<ServerSession>,
    paths: HashMap<PathId, ServerPath>,
    /// Application frames the daemon delivered, in delivery order.
    received: Vec<AppFrame>,
    /// Whether the daemon acknowledges data records immediately.
    ack_data: bool,
    /// Completes the Noise handshake but never answers `Open`.
    withhold_welcome: bool,
    /// Like an older daemon refusing a stale ticket: completes Noise, reads
    /// `Open`, then closes the socket without a reject.
    drop_on_open: bool,
    /// Paths this peer closed, for the harness to report to the engine.
    dropped: Vec<PathId>,
    /// Closes these paths at `Open`, whatever it carries.
    drop_open_on: HashSet<PathId>,
    /// Health pings received, per path.
    pings: HashMap<PathId, usize>,
}

impl Peer {
    fn new(identity: DeviceIdentity, client: [u8; 32]) -> Self {
        Self {
            identity,
            policy: PairingPolicy::new([client]),
            session_id: CLIENT_SESSION,
            session: None,
            paths: HashMap::new(),
            received: Vec::new(),
            ack_data: true,
            withhold_welcome: false,
            drop_on_open: false,
            dropped: Vec::new(),
            drop_open_on: HashSet::new(),
            pings: HashMap::new(),
        }
    }

    fn forget_paths(&mut self) {
        self.paths.clear();
    }

    /// Feeds one client packet and returns the packets to send back.
    fn feed(&mut self, path_id: PathId, bytes: &[u8], now: u64) -> Vec<Vec<u8>> {
        let packet = Packet::decode(bytes).expect("decode client packet");
        assert_eq!(packet.session_id, self.session_id);
        let mut out = Vec::new();
        match packet.kind {
            PacketKind::Handshake => {
                let path = self.paths.entry(path_id).or_insert_with(|| {
                    ServerPath::new(
                        self.session_id,
                        self.identity.clone(),
                        None,
                        RekeyLimits::default(),
                    )
                });
                let step = path
                    .on_handshake(&packet.body, &self.policy)
                    .expect("handshake");
                let reply = match step {
                    ServerHandshakeStep::Reply(reply) => Some(reply),
                    ServerHandshakeStep::PairedThroughPsk { reply, .. } => reply,
                    ServerHandshakeStep::Complete { reply, .. } => reply,
                    ServerHandshakeStep::Waiting => None,
                    ServerHandshakeStep::Rejected(reason) => {
                        panic!("peer rejected the path: {reason:?}")
                    }
                };
                if let Some(reply) = reply {
                    out.push(handshake_packet(self.session_id, reply));
                }
            }
            PacketKind::Record => {
                let path = self
                    .paths
                    .get_mut(&path_id)
                    .expect("record on unknown path");
                let plaintext = path.open(&packet.body).expect("open record");
                let record = Record::decode_plaintext(&plaintext).expect("decode record");
                match record.kind {
                    RecordKind::Data => {
                        let session = self.session.as_mut().expect("session attached");
                        let incoming = Incoming {
                            kind: IncomingKind::Data,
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
                        let frames = session.on_record(path_id, incoming, now).expect("record");
                        self.received.extend(frames);
                        if self.ack_data {
                            let (ack, ack_bits) = session.ack_state();
                            out.push(seal(path, self.session_id, Record::ack(ack, ack_bits)));
                        }
                    }
                    RecordKind::Ack => {
                        let session = self.session.as_mut().expect("session attached");
                        let incoming = Incoming {
                            kind: IncomingKind::Ack,
                            binary: false,
                            compressed: false,
                            msg_id: 0,
                            frag_index: 0,
                            frag_last: true,
                            seq: 0,
                            ack: record.ack,
                            ack_bits: record.ack_bits,
                            payload: Vec::new(),
                        };
                        session.on_record(path_id, incoming, now).expect("ack");
                    }
                    RecordKind::Control => match Control::decode(&record.payload).expect("control")
                    {
                        Control::Open { .. } if self.withhold_welcome => {}
                        Control::Open { .. }
                            if self.drop_on_open || self.drop_open_on.contains(&path_id) =>
                        {
                            self.dropped.push(path_id);
                        }
                        // The real daemon refuses a ticketless `Open` for a
                        // session id it already holds ("session id is already
                        // in use") and drops the socket without a reject.
                        Control::Open { token: None, .. } if self.session.is_some() => {
                            self.dropped.push(path_id);
                        }
                        Control::Open {
                            recv_next,
                            send_next,
                            ..
                        } => {
                            let session = self.session.get_or_insert_with(|| {
                                ServerSession::with_token(self.session_id, DAEMON_TOKEN, now)
                            });
                            let welcome = session
                                .attach(path_id, recv_next, send_next, now)
                                .expect("attach");
                            let (ack, ack_bits) = session.ack_state();
                            let mut record = Record::control(&welcome);
                            record.ack = ack;
                            record.ack_bits = ack_bits;
                            out.push(seal(path, self.session_id, record));
                            for outgoing in session.sendable(now, true) {
                                out.push(seal_outgoing(path, self.session_id, outgoing));
                            }
                        }
                        Control::Ping { nonce, sent_ms } => {
                            *self.pings.entry(path_id).or_default() += 1;
                            let session = self.session.as_ref().expect("session attached");
                            let (ack, ack_bits) = session.ack_state();
                            let mut reply = Record::control(&Control::Pong { nonce, sent_ms });
                            reply.ack = ack;
                            reply.ack_bits = ack_bits;
                            out.push(seal(path, self.session_id, reply));
                        }
                        Control::Pong { .. } | Control::Welcome { .. } => {}
                        Control::Close { .. } => {}
                    },
                }
            }
            PacketKind::Reject => panic!("client rejected a path"),
        }
        out
    }

    fn queue(&mut self, frame: AppFrame, now: u64) {
        self.session
            .as_mut()
            .expect("session attached")
            .send(frame, now)
            .expect("queue frame");
    }
}

fn handshake_packet(session_id: [u8; SESSION_ID_LEN], body: Vec<u8>) -> Vec<u8> {
    Packet {
        kind: PacketKind::Handshake,
        session_id,
        body,
    }
    .encode()
}

fn seal(path: &mut ServerPath, session_id: [u8; SESSION_ID_LEN], record: Record) -> Vec<u8> {
    let plaintext = record.encode_plaintext().expect("encode record");
    let ciphertext = path.seal(&plaintext).expect("seal record");
    Packet {
        kind: PacketKind::Record,
        session_id,
        body: ciphertext,
    }
    .encode()
}

fn seal_outgoing(
    path: &mut ServerPath,
    session_id: [u8; SESSION_ID_LEN],
    outgoing: rein_transport::session::Outgoing,
) -> Vec<u8> {
    let record = Record {
        kind: RecordKind::Data,
        binary: outgoing.binary,
        compressed: outgoing.compressed,
        inflates: false,
        msg_id: outgoing.msg_id,
        frag_index: outgoing.frag_index,
        frag_last: outgoing.frag_last,
        seq: outgoing.seq,
        ack: 0,
        ack_bits: 0,
        payload: outgoing.payload.to_vec(),
    };
    seal(path, session_id, record)
}

struct Harness {
    engine: TransportEngine,
    peer: Peer,
    paths: Vec<PathId>,
    pending: VecDeque<(u64, PathId, Vec<u8>)>,
    delays: HashMap<PathId, u64>,
    /// Paths whose network is gone: packets are lost and re-dials fail.
    down: HashSet<PathId>,
    /// Re-dials the engine asked for, in order.
    redials: Vec<(u64, PathId)>,
    /// The close the engine reported, when a test allows one.
    closed: Option<String>,
    allow_close: bool,
    frames: Vec<AppFrame>,
    now: u64,
}

impl Harness {
    fn start(config: EngineConfig, kinds: &[TransportPathKind], peer: Peer) -> Self {
        let peer = peer;
        let mut engine = TransportEngine::new(config).expect("engine");
        let paths = kinds
            .iter()
            .enumerate()
            .map(|(index, kind)| {
                engine.add_path(PathSpec {
                    kind: *kind,
                    endpoint: format!("path-{index}"),
                })
            })
            .collect();
        Self {
            engine,
            peer,
            paths,
            pending: VecDeque::new(),
            delays: HashMap::new(),
            down: HashSet::new(),
            redials: Vec::new(),
            closed: None,
            allow_close: false,
            frames: Vec::new(),
            now: 0,
        }
    }

    fn establish(&mut self) {
        for path in self.paths.clone() {
            let effects = self.engine.on_path_open(path, self.now).expect("open path");
            self.apply(effects, self.now);
        }
        let mut guard = 0;
        while !self.engine.is_established() {
            self.now += 5;
            let effects = self.engine.tick(self.now);
            self.apply(effects, self.now);
            guard += 1;
            assert!(guard < 200, "session did not establish");
        }
    }

    fn apply(&mut self, effects: Vec<Effect>, now: u64) {
        let mut redials = Vec::new();
        for effect in effects {
            match effect {
                Effect::Send { path, packet } => {
                    if self.down.contains(&path) {
                        continue;
                    }
                    let at = now + self.delays.get(&path).copied().unwrap_or(0);
                    self.pending.push_back((at, path, packet));
                }
                Effect::Frame(frame) => self.frames.push(frame),
                Effect::Established(_) | Effect::Status(_) => {}
                Effect::Redial { path } => redials.push(path),
                Effect::Closed { reason } => {
                    assert!(self.allow_close, "session closed unexpectedly: {reason}");
                    self.closed = Some(reason);
                }
            }
        }
        for path in redials {
            self.redials.push((now, path));
            // The adapter replaces the socket: anything still in flight on the
            // old one is gone, and the daemon sees a brand-new path.
            self.pending.retain(|(_, pending, _)| *pending != path);
            self.peer.paths.remove(&path);
            let effects = if self.down.contains(&path) {
                self.engine.on_path_closed(path, now)
            } else {
                self.engine.on_path_open(path, now).expect("re-dial opens")
            };
            self.apply(effects, now);
        }
        self.pump(now);
    }

    fn state(&self) -> TransportSessionState {
        self.engine.status().state
    }

    fn pump(&mut self, limit: u64) {
        loop {
            let due = self
                .pending
                .iter()
                .enumerate()
                .filter(|(_, (at, _, _))| *at <= limit)
                .min_by_key(|(_, (at, _, _))| *at)
                .map(|(index, _)| index);
            let Some(index) = due else { break };
            let (at, path, packet) = self.pending.remove(index).expect("due packet");
            let replies = self.peer.feed(path, &packet, at);
            let dropped = std::mem::take(&mut self.peer.dropped);
            for closed in dropped {
                self.pending.retain(|(_, pending, _)| *pending != closed);
                self.peer.paths.remove(&closed);
                let effects = self.engine.on_path_closed(closed, at);
                self.apply(effects, at);
            }
            for reply in replies {
                // A late packet can arrive after the path already timed out.
                // The production supervisor treats that as a path-local error,
                // so the harness does the same instead of aborting the test.
                if let Ok(effects) = self.engine.on_packet(path, &reply, at) {
                    self.apply(effects, at);
                }
            }
        }
    }

    fn send(&mut self, text: &str) {
        let effects = self
            .engine
            .send(AppFrame::text(text), self.now)
            .expect("send frame");
        self.apply(effects, self.now);
    }

    fn tick(&mut self, now: u64) {
        self.now = now;
        let effects = self.engine.tick(now);
        self.apply(effects, now);
    }

    fn advance(&mut self, until: u64) {
        while self.now < until {
            let next = (self.now + 25).min(until);
            self.tick(next);
        }
    }

    fn active(&self) -> PathId {
        self.engine.active_path().expect("active path")
    }

    fn texts(&self) -> Vec<String> {
        self.frames
            .iter()
            .map(|frame| frame.as_text().expect("text frame").to_owned())
            .collect()
    }

    fn peer_texts(&self) -> Vec<String> {
        self.peer
            .received
            .iter()
            .map(|frame| frame.as_text().expect("text frame").to_owned())
            .collect()
    }

    fn into_peer(self) -> Peer {
        self.peer
    }
}

fn identities() -> (DeviceIdentity, DeviceIdentity) {
    (
        DeviceIdentity::generate().expect("client identity"),
        DeviceIdentity::generate().expect("daemon identity"),
    )
}

fn config(
    client: &DeviceIdentity,
    daemon: &DeviceIdentity,
    resume: Option<rein_transport::session::ResumeTicket>,
) -> EngineConfig {
    let mut config =
        EngineConfig::new(CLIENT_SESSION, client.clone(), daemon.public().noise_public);
    config.resume = resume;
    config
}

#[test]
fn reordered_and_duplicated_records_deliver_once_in_order() {
    use rein_transport::session::{Incoming, IncomingKind, SessionLayer};

    // A Noise path is an ordered stream (TCP or a relay stream), so the
    // reordering and duplication that matters is at the session layer: a
    // retransmitted record carries the same sequence number but a fresh
    // ciphertext. Drive the public session API directly.
    let mut sender = SessionLayer::new();
    for text in ["one", "two", "three"] {
        sender.enqueue(AppFrame::text(text), 0).expect("enqueue");
    }
    let outgoing = sender.sendable(0, 250, true);
    assert_eq!(outgoing.len(), 3);

    let mut receiver = SessionLayer::new();
    for index in [2usize, 0, 1, 0, 1] {
        let record = &outgoing[index];
        receiver
            .on_record(
                Incoming {
                    kind: IncomingKind::Data,
                    binary: record.binary,
                    compressed: record.compressed,
                    msg_id: record.msg_id,
                    frag_index: record.frag_index,
                    frag_last: record.frag_last,
                    seq: record.seq,
                    ack: 0,
                    ack_bits: 0,
                    payload: record.payload.to_vec(),
                },
                0,
            )
            .expect("receive record");
    }

    let delivered: Vec<String> = receiver
        .take_deliveries()
        .iter()
        .map(|frame| frame.as_text().expect("text frame").to_owned())
        .collect();
    assert_eq!(delivered, vec!["one", "two", "three"]);
}

#[test]
fn failover_moves_unacknowledged_frames_without_loss_or_duplication() {
    let (client, daemon) = identities();
    let mut peer = Peer::new(daemon.clone(), client.public().noise_public);
    peer.ack_data = false;
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Direct, TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    let direct = harness.active();

    // Everything the client sends on the direct path is lost: the peer never
    // sees it and never acknowledges it.
    harness.delays.insert(direct, 5_000);
    for index in 0..20 {
        harness.send(&format!("frame-{index}"));
    }
    assert!(harness.peer_texts().is_empty());

    // Keep the direct path silent until the engine declares it dead.
    let failure_at = harness.now;
    let mut guard = 0;
    while harness.active() == direct {
        harness.now += 25;
        harness.tick(harness.now);
        guard += 1;
        assert!(guard < 200, "engine never failed over");
    }
    let failover_ms = harness.now - failure_at;
    assert!(
        failover_ms < 2_000,
        "failover took {failover_ms} ms, expected under 2 s"
    );
    assert_eq!(
        harness.engine.path_state(direct),
        Some(rein_protocol::TransportPathState::Failed)
    );

    // Deliver the retransmissions on the relay path and check the peer saw each
    // application frame exactly once, in order.
    harness.advance(harness.now + 1_000);
    let expected: Vec<String> = (0..20).map(|index| format!("frame-{index}")).collect();
    assert_eq!(harness.peer_texts(), expected);
}

#[test]
fn switching_back_waits_for_a_sustained_rtt_margin() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    // Two Tailscale paths share a rank, so only RTT decides between them.
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Tailscale, TransportPathKind::Tailscale],
        peer,
    );
    harness.establish();
    // Let both paths complete a probe round so each has a baseline RTT.
    harness.advance(500);
    let first = harness.active();
    let second = *harness.paths.iter().find(|id| **id != first).unwrap();
    assert!(harness.engine.path_rtt(first).is_some());
    assert!(harness.engine.path_rtt(second).is_some());

    // Make the active path dramatically slower and the standby faster. The
    // margin is large enough that the first slow sample already wins, so the
    // test can count the confirmation ticks exactly.
    harness.delays.insert(first, 700);
    harness.delays.insert(second, 20);

    // Advance until the slow path's next probe lands and its RTT is known.
    let mut guard = 0;
    while harness.engine.path_rtt(first).unwrap_or(0) < 150 {
        harness.now += 25;
        harness.tick(harness.now);
        guard += 1;
        assert!(guard < 200, "slow path RTT was never measured");
    }
    assert!(harness.engine.path_rtt(second).unwrap_or(u32::MAX) <= 40);
    assert_eq!(harness.engine.active_path(), Some(first));

    // One evaluation only records the candidate; the second performs the switch.
    harness.tick(harness.now + 25);
    assert_eq!(
        harness.engine.active_path(),
        Some(first),
        "a single better sample must not flap the path"
    );
    harness.tick(harness.now + 25);
    assert_eq!(harness.engine.active_path(), Some(second));
}

#[test]
fn a_new_rtt_makes_the_next_deadline_now_so_paths_are_ranked_at_once() {
    // An adapter that sleeps until `next_deadline` must still consider a
    // switch right after a reply puts another path ahead of the active one,
    // as a fixed-interval tick did, rather than at the next probe.
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Tailscale, TransportPathKind::Tailscale],
        peer,
    );
    harness.establish();
    harness.advance(500);
    let active = harness.active();
    harness.delays.insert(active, 700);
    let mut guard = 0;
    loop {
        harness.tick(harness.now + 25);
        let ahead = harness.paths.iter().any(|path| {
            *path != active
                && harness.engine.path_rtt(*path).unwrap_or(u32::MAX)
                    < harness.engine.path_rtt(active).unwrap_or(0)
        });
        if ahead && harness.engine.active_path() == Some(active) {
            break;
        }
        guard += 1;
        assert!(guard < 400, "the standby never got ahead");
    }
    // The slow sample landed after this tick's ranking: the engine asks for
    // the next tick now, not at its next probe.
    assert_eq!(harness.engine.next_deadline(harness.now), Some(harness.now));
}

#[test]
fn resume_reconnects_without_replaying_delivered_frames() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Direct],
        peer,
    );
    harness.establish();
    harness.send("before-disconnect");
    assert_eq!(harness.peer_texts(), vec!["before-disconnect"]);
    let ticket = harness.engine.ticket().expect("resume ticket");

    // The daemon continues the session while the client is away.
    let mut peer = harness.into_peer();
    peer.queue(AppFrame::text("while-away"), 100);
    peer.forget_paths();

    let mut resumed = Harness::start(
        config(&client, &daemon, Some(ticket)),
        &[TransportPathKind::Tailscale],
        peer,
    );
    resumed.now = 100;
    resumed.establish();
    resumed.advance(250);

    assert_eq!(resumed.texts(), vec!["while-away"]);
    assert_eq!(
        resumed.peer_texts(),
        vec!["before-disconnect"],
        "a delivered frame must not be replayed after resume"
    );
    assert_eq!(resumed.engine.session_id(), &CLIENT_SESSION);
}

/// A direct path, the daemon's view of it, and nothing else.
fn single_path_harness(kind: TransportPathKind) -> (Harness, PathId) {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(config(&client, &daemon, None), &[kind], peer);
    harness.establish();
    let path = harness.active();
    (harness, path)
}

/// Ticks until `done` holds, failing after `limit_ms` of virtual time.
fn tick_until(harness: &mut Harness, limit_ms: u64, mut done: impl FnMut(&Harness) -> bool) -> u64 {
    let started = harness.now;
    while !done(harness) {
        assert!(
            harness.now - started <= limit_ms,
            "condition not reached within {limit_ms} ms"
        );
        harness.tick(harness.now + 25);
    }
    harness.now - started
}

#[test]
fn path_timeouts_depend_on_the_kind_of_path() {
    let defaults = EngineConfig::new(
        CLIENT_SESSION,
        DeviceIdentity::generate().unwrap(),
        DeviceIdentity::generate().unwrap().public().noise_public,
    );
    assert!(defaults.path_timeout_for(TransportPathKind::Direct) <= 2_000);
    assert_eq!(
        defaults.path_timeout_for(TransportPathKind::Tailscale),
        3_000
    );
    assert_eq!(defaults.path_timeout_for(TransportPathKind::Relay), 4_000);

    // A relay that stalls for three seconds (cellular, a busy relay) keeps the
    // session on it; a direct path silent for as long is declared dead.
    for (kind, survives) in [
        (TransportPathKind::Relay, true),
        (TransportPathKind::Tailscale, true),
        (TransportPathKind::Direct, false),
    ] {
        let (mut harness, path) = single_path_harness(kind);
        harness.down.insert(path);
        let stalled_at = harness.now;
        harness.advance(stalled_at + 2_900);
        let state = harness.engine.path_state(path);
        if survives {
            assert_eq!(
                state,
                Some(TransportPathState::Active),
                "{kind:?} gave up too early"
            );
        } else {
            assert_ne!(
                state,
                Some(TransportPathState::Active),
                "{kind:?} should have failed"
            );
        }
    }

    // ...but the relay is not trusted forever.
    let (mut harness, path) = single_path_harness(TransportPathKind::Relay);
    harness.down.insert(path);
    let waited = tick_until(&mut harness, 5_000, |h| h.engine.active_path().is_none());
    assert!(
        (4_000..=4_300).contains(&waited),
        "relay failed after {waited} ms"
    );
}

#[test]
fn a_missing_sealed_relay_record_requires_a_new_path_and_replay() {
    let (mut harness, path) = single_path_harness(TransportPathKind::Relay);
    let now = harness.now;
    harness.peer.queue(AppFrame::text("before"), now);
    harness.peer.queue(AppFrame::text("missing"), now);
    let mut outgoing = harness
        .peer
        .session
        .as_mut()
        .unwrap()
        .sendable(now, false)
        .into_iter();
    let server = harness.peer.paths.get_mut(&path).unwrap();
    let first = seal_outgoing(server, CLIENT_SESSION, outgoing.next().unwrap());
    // A full relay queue loses a packet *after* the sender sealed it.
    let _lost = seal_outgoing(server, CLIENT_SESSION, outgoing.next().unwrap());
    let probe = seal(
        server,
        CLIENT_SESSION,
        Record::control(&Control::Ping {
            nonce: 2,
            sent_ms: now,
        }),
    );
    let effects = harness.engine.on_packet(path, &first, now).unwrap();
    harness.apply(effects, now);
    assert_eq!(harness.texts(), vec!["before"]);
    assert!(matches!(
        harness.engine.on_packet(path, &probe, now),
        Err(rein_transport::engine::EngineError::Noise(_))
    ));
    assert_eq!(
        harness.engine.path_state(path),
        Some(TransportPathState::Failed)
    );
    harness.peer.session.as_mut().unwrap().detach(path);
    tick_until(&mut harness, 5_000, |h| h.frames.len() >= 2);
    assert_eq!(harness.redials.len(), 1);
    assert_eq!(harness.active(), path);
    assert_eq!(harness.texts(), vec!["before", "missing"]);
    let end = harness.now + 500;
    harness.advance(end);
    assert_eq!(
        harness
            .peer
            .session
            .as_ref()
            .unwrap()
            .layer
            .unacked_records(),
        0
    );
    assert_eq!(harness.frames.len(), 2);
}

#[test]
fn an_active_relay_can_make_progress_while_its_pong_is_queued() {
    let (mut harness, path) = single_path_harness(TransportPathKind::Relay);
    let start = harness.now;
    // Withhold the response to a probe, but deliver authenticated records
    // every 2 s for longer than the original 4 s ping deadline.
    harness.engine.tick(start + 1_500);
    for n in 1..=6 {
        let now = start + n * 2_000;
        let packet = seal(
            harness.peer.paths.get_mut(&path).unwrap(),
            CLIENT_SESSION,
            Record::ack(0, 0),
        );
        harness.engine.on_packet(path, &packet, now).unwrap();
        harness.engine.tick(now);
        assert_eq!(harness.engine.active_path(), Some(path));
    }
    harness.engine.tick(start + 16_001);
    assert_eq!(harness.engine.active_path(), None);
}

#[test]
fn a_closed_socket_fails_its_path_at_once_whatever_the_timeout() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Relay, TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    let active = harness.active();
    let effects = harness.engine.on_path_closed(active, harness.now);
    harness.apply(effects, harness.now);
    assert_ne!(harness.engine.active_path(), Some(active));
    assert!(
        harness.engine.active_path().is_some(),
        "the standby took over at once"
    );
}

#[test]
fn losing_every_path_re_dials_and_resumes_without_a_new_session() {
    let (mut harness, path) = single_path_harness(TransportPathKind::Direct);
    harness.send("before");
    assert_eq!(harness.peer_texts(), vec!["before"]);
    let ticket = harness.engine.ticket().expect("ticket");

    // The network goes away: the socket closes and every re-dial fails.
    harness.down.insert(path);
    let effects = harness.engine.on_path_closed(path, harness.now);
    harness.apply(effects, harness.now);
    assert_eq!(harness.state(), TransportSessionState::Degraded);

    // Frames sent while degraded are queued in the session, not refused.
    harness.send("while-down");
    harness.advance(harness.now + 20_000);
    assert_eq!(
        harness.state(),
        TransportSessionState::Degraded,
        "the session stays resumable, it is not reported offline"
    );
    assert!(harness.closed.is_none());

    // Re-dials back off from 250 ms to a 5 s ceiling, with jitter.
    let gaps: Vec<u64> = harness
        .redials
        .windows(2)
        .map(|pair| pair[1].0 - pair[0].0)
        .collect();
    assert!(gaps.len() >= 5, "expected several re-dials, got {gaps:?}");
    assert!(gaps[0] <= 500, "first retry should be quick: {gaps:?}");
    assert!(
        gaps.iter().all(|gap| *gap <= 5_025),
        "backoff exceeded the cap: {gaps:?}"
    );
    assert!(
        gaps.iter().rev().take(2).all(|gap| *gap >= 2_500),
        "backoff never grew: {gaps:?}"
    );

    // The network returns. The next re-dial resumes the same logical session:
    // no `Closed`, same ticket, and the queued frame arrives exactly once.
    harness.down.remove(&path);
    tick_until(&mut harness, 6_000, |h| {
        h.engine.active_path() == Some(path)
    });
    harness.advance(harness.now + 500);
    assert_eq!(harness.state(), TransportSessionState::Online);
    assert_eq!(harness.engine.ticket(), Some(ticket));
    assert_eq!(harness.peer_texts(), vec!["before", "while-down"]);
}

#[test]
fn no_path_back_within_the_resume_grace_reports_offline() {
    let (mut harness, path) = single_path_harness(TransportPathKind::Relay);
    harness.allow_close = true;
    harness.down.insert(path);
    let effects = harness.engine.on_path_closed(path, harness.now);
    harness.apply(effects, harness.now);
    let lost_at = harness.now;
    harness.advance(lost_at + 119_000);
    assert!(harness.closed.is_none(), "gave up before the grace ran out");
    harness.advance(lost_at + 121_000);
    assert_eq!(harness.closed.as_deref(), Some(RESUME_GRACE_EXPIRED_REASON));
    assert_eq!(harness.state(), TransportSessionState::Offline);
}

#[test]
fn redial_now_skips_the_backoff_and_checks_live_paths() {
    let (mut harness, path) = single_path_harness(TransportPathKind::Relay);
    harness.down.insert(path);
    let effects = harness.engine.on_path_closed(path, harness.now);
    harness.apply(effects, harness.now);
    // Let the backoff grow to its ceiling.
    harness.advance(harness.now + 30_000);
    harness.down.remove(&path);
    let before = harness.redials.len();
    let effects = harness.engine.redial_now(harness.now);
    harness.apply(effects, harness.now);
    assert_eq!(harness.redials.len(), before + 1, "a wake re-dials at once");
    harness.advance(harness.now + 200);
    assert_eq!(harness.engine.active_path(), Some(path));

    // On a live but silently dead socket a wake probe fails the path well
    // before the relay's four-second timeout.
    harness.down.insert(path);
    let effects = harness.engine.redial_now(harness.now);
    harness.apply(effects, harness.now);
    let waited = tick_until(&mut harness, 2_000, |h| h.engine.active_path().is_none());
    assert!(waited <= 1_600, "wake probe took {waited} ms");
}

#[test]
fn after_a_wake_the_first_path_to_answer_is_due_at_once() {
    // A deadline-driven caller must switch as soon as another confirmed path
    // answers a wake probe the active one still owes (ADR-113), not when the
    // active path's wake probe times out.
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Tailscale, TransportPathKind::Tailscale],
        peer,
    );
    harness.establish();
    harness.advance(harness.now + 500);
    let active = harness.active();
    let standby = *harness.paths.iter().find(|id| **id != active).unwrap();
    // Same RTT on both, so ranking alone would not switch.
    harness.delays.insert(active, 5_000);
    harness.delays.insert(standby, 10);
    let effects = harness.engine.redial_now(harness.now);
    harness.apply(effects, harness.now);
    // Deliver the standby's answer without ticking.
    harness.pump(harness.now + 20);
    let now = harness.now + 20;
    assert_eq!(harness.engine.active_path(), Some(active));
    assert_eq!(harness.engine.next_deadline(now), Some(now));
    harness.tick(now);
    assert_eq!(harness.engine.active_path(), Some(standby));
}

#[test]
fn a_refused_resume_ends_the_session_at_once() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut config = config(&client, &daemon, None);
    config.resume = Some(rein_transport::session::ResumeTicket {
        session_id: CLIENT_SESSION,
        token: [0x11; TOKEN_LEN],
    });
    let mut harness = Harness::start(
        config,
        &[TransportPathKind::Direct, TransportPathKind::Relay],
        peer,
    );
    harness.allow_close = true;
    let paths = harness.paths.clone();
    for path in &paths {
        let effects = harness.engine.on_path_open(*path, 0).expect("open");
        // Hold the handshakes: the daemon refuses before answering them.
        drop(effects);
    }
    let reject = Packet {
        kind: PacketKind::Reject,
        session_id: CLIENT_SESSION,
        body: vec![rein_transport::wire::RejectReason::SessionExpired as u8],
    }
    .encode();
    let effects = harness
        .engine
        .on_packet(paths[0], &reject, 10)
        .expect("reject");
    harness.apply(effects, 10);
    assert_eq!(
        harness.closed.as_deref(),
        Some(SESSION_EXPIRED_REASON),
        "one refusal is enough: the other path would get the same answer"
    );
}

#[test]
fn a_late_packet_on_a_failed_path_is_ignored() {
    let (mut harness, path) = single_path_harness(TransportPathKind::Direct);
    harness.down.insert(path);
    tick_until(&mut harness, 3_000, |h| h.engine.active_path().is_none());
    // A packet the old socket still delivers must not be an error.
    let stale = Packet {
        kind: PacketKind::Record,
        session_id: CLIENT_SESSION,
        body: vec![0u8; 64],
    }
    .encode();
    assert_eq!(
        harness.engine.path_state(path),
        Some(TransportPathState::Failed)
    );
    assert_eq!(
        harness.engine.on_packet(path, &stale, harness.now),
        Ok(Vec::new())
    );
}

#[test]
fn frames_beyond_the_window_during_an_outage_arrive_once_in_order() {
    // The in-memory harness answers packets recursively; a burst of 1 300
    // frames needs more than the default test stack.
    std::thread::Builder::new()
        .stack_size(256 * 1024 * 1024)
        .spawn(overflow_survives_an_outage)
        .expect("spawn")
        .join()
        .expect("overflow test");
}

fn overflow_survives_an_outage() {
    let (mut harness, path) = single_path_harness(TransportPathKind::Direct);
    harness.down.insert(path);
    let effects = harness.engine.on_path_closed(path, harness.now);
    harness.apply(effects, harness.now);

    // More than the 1024-record window: the rest waits in the overflow queue.
    let total = rein_transport::session::DEFAULT_WINDOW_RECORDS + 300;
    for index in 0..total {
        harness.send(&format!("frame-{index}"));
    }
    assert!(harness.engine.queued_frames() >= 300);

    harness.down.remove(&path);
    tick_until(&mut harness, 6_000, |h| {
        h.engine.active_path() == Some(path)
    });
    let mut guard = 0;
    while harness.peer_texts().len() < total {
        harness.tick(harness.now + 25);
        guard += 1;
        assert!(
            guard < 2_000,
            "only {} frames arrived",
            harness.peer_texts().len()
        );
    }
    let expected: Vec<String> = (0..total).map(|index| format!("frame-{index}")).collect();
    assert_eq!(harness.peer_texts(), expected);
    assert_eq!(harness.engine.queued_frames(), 0);
}

#[test]
fn a_full_overflow_queue_refuses_the_send_with_backpressure() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut config = config(&client, &daemon, None);
    config.max_queued_bytes = 1_000;
    let mut harness = Harness::start(config, &[TransportPathKind::Direct], peer);
    harness.establish();
    let path = harness.active();
    harness.down.insert(path);
    let effects = harness.engine.on_path_closed(path, harness.now);
    harness.apply(effects, harness.now);

    let payload = "x".repeat(100);
    let mut accepted = 0;
    let refused = loop {
        match harness.engine.send(AppFrame::text(&payload), harness.now) {
            Ok(effects) => {
                harness.apply(effects, harness.now);
                accepted += 1;
                assert!(accepted < 5_000, "the overflow is not bounded");
            }
            Err(error) => break error,
        }
    };
    assert_eq!(
        refused,
        rein_transport::engine::EngineError::Session(
            rein_transport::session::SessionError::Backpressure
        )
    );
    // The window (1024 records) plus 1 000 bytes of 100-byte frames.
    assert_eq!(
        accepted,
        rein_transport::session::DEFAULT_WINDOW_RECORDS + 10
    );
}

#[test]
fn a_resume_the_daemon_has_not_confirmed_never_looks_online() {
    let (mut harness, path) = single_path_harness(TransportPathKind::Relay);
    harness.allow_close = true;
    harness.down.insert(path);
    let effects = harness.engine.on_path_closed(path, harness.now);
    harness.apply(effects, harness.now);
    let lost_at = harness.now;
    harness.advance(lost_at + 119_800);

    // The network returns just before the grace ends; Noise completes, but
    // the daemon never confirms the resume.
    harness.down.remove(&path);
    harness.peer.withhold_welcome = true;
    let effects = harness.engine.redial_now(harness.now);
    harness.apply(effects, harness.now);
    harness.advance(lost_at + 119_950);
    assert_eq!(harness.engine.active_path(), None);
    assert_eq!(harness.state(), TransportSessionState::Degraded);
    assert_ne!(
        harness.engine.path_state(path),
        Some(TransportPathState::Ready),
        "a path is usable only after its Welcome"
    );

    harness.advance(lost_at + 121_000);
    assert_eq!(harness.closed.as_deref(), Some(RESUME_GRACE_EXPIRED_REASON));
    assert_eq!(harness.state(), TransportSessionState::Offline);
}

#[test]
fn traffic_stays_on_a_working_path_while_another_resumes_unconfirmed() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Direct, TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    harness.advance(harness.now + 300);
    let direct = harness.paths[0];
    let relay = harness.paths[1];
    assert_eq!(harness.active(), direct);

    // Direct drops; the relay carries the session.
    let effects = harness.engine.on_path_closed(direct, harness.now);
    harness.apply(effects, harness.now);
    assert_eq!(harness.active(), relay);
    // Direct is re-dialed and its Noise handshake completes, but the daemon
    // never confirms it: the session must stay on the relay.
    harness.peer.withhold_welcome = true;
    harness.advance(harness.now + 2_000);
    assert!(harness.redials.iter().any(|(_, id)| *id == direct));
    assert_eq!(harness.active(), relay);
}

#[test]
fn an_older_daemon_dropping_a_stale_resume_ends_the_session_as_expired() {
    let (mut harness, path) = single_path_harness(TransportPathKind::Direct);
    harness.allow_close = true;
    // The daemon restarted: it completes Noise, reads the stale ticket in
    // `Open` and closes the socket, saying nothing.
    harness.peer.drop_on_open = true;
    let effects = harness.engine.on_path_closed(path, harness.now);
    harness.apply(effects, harness.now);
    harness.advance(harness.now + 3_000);
    assert_eq!(
        harness.closed.as_deref(),
        Some(SESSION_EXPIRED_REASON),
        "two silent refusals end the session instead of re-dialing for two minutes"
    );
}

#[test]
fn a_busy_resume_keeps_the_ticket_and_delivers_queued_frames_on_retry() {
    let (mut harness, path) = single_path_harness(TransportPathKind::Direct);
    let ticket = harness.engine.ticket().unwrap();
    harness.send("before");
    harness.peer.withhold_welcome = true;
    let effects = harness.engine.on_path_closed(path, harness.now);
    harness.apply(effects, harness.now);
    assert_eq!(harness.state(), TransportSessionState::Degraded);
    harness.send("waiting");
    let busy = Packet {
        kind: PacketKind::Reject,
        session_id: CLIENT_SESSION,
        body: vec![rein_transport::wire::RejectReason::Busy as u8],
    }
    .encode();
    let effects = harness.engine.on_packet(path, &busy, harness.now).unwrap();
    harness.apply(effects, harness.now);
    assert_eq!(harness.engine.ticket(), Some(ticket));
    // The close after an explicit Busy is not a silent refusal either.
    let effects = harness.engine.on_path_closed(path, harness.now);
    harness.apply(effects, harness.now);
    harness.peer.withhold_welcome = false;
    tick_until(&mut harness, 6_000, |h| {
        h.engine.active_path() == Some(path)
    });
    harness.advance(harness.now + 500);
    assert_eq!(harness.engine.ticket(), Some(ticket));
    assert_eq!(harness.peer_texts(), vec!["before", "waiting"]);
}

#[test]
fn a_busy_first_attempt_with_a_saved_ticket_stays_retryable() {
    let (client, daemon) = identities();
    let ticket = rein_transport::session::ResumeTicket {
        session_id: CLIENT_SESSION,
        token: DAEMON_TOKEN,
    };
    let mut harness = Harness::start(
        config(&client, &daemon, Some(ticket)),
        &[TransportPathKind::Direct],
        Peer::new(daemon, client.public().noise_public),
    );
    let path = harness.paths[0];
    harness.engine.on_path_open(path, 0).unwrap();
    let busy = Packet {
        kind: PacketKind::Reject,
        session_id: CLIENT_SESSION,
        body: vec![rein_transport::wire::RejectReason::Busy as u8],
    }
    .encode();
    let effects = harness.engine.on_packet(path, &busy, 1).unwrap();
    assert!(
        effects.iter().any(
            |effect| matches!(effect, Effect::Closed { reason } if reason == "daemon is busy")
        )
    );
    assert_eq!(harness.engine.ticket(), Some(ticket));
}

#[test]
fn a_definitive_rejection_of_the_current_ticket_ends_the_session() {
    use rein_transport::wire::RejectReason;
    for (reject, expected) in [
        (RejectReason::NotPaired, SESSION_EXPIRED_REASON),
        (RejectReason::BadHandshake, SESSION_EXPIRED_REASON),
        (RejectReason::Revoked, "device was revoked"),
        (RejectReason::Unsupported, "unsupported transport version"),
    ] {
        let (mut harness, path) = single_path_harness(TransportPathKind::Direct);
        harness.allow_close = true;
        let packet = Packet {
            kind: PacketKind::Reject,
            session_id: CLIENT_SESSION,
            body: vec![reject as u8],
        }
        .encode();
        // A re-dialed path's handshake is refused.
        harness.engine.on_path_closed(path, harness.now);
        let _ = harness.engine.on_path_open(path, harness.now);
        let effects = harness
            .engine
            .on_packet(path, &packet, harness.now)
            .expect("reject");
        harness.apply(effects, harness.now);
        assert_eq!(harness.closed.as_deref(), Some(expected), "{reject:?}");
    }
}

#[test]
fn a_restarting_relay_is_re_dialed_within_three_seconds_without_backoff() {
    for seed in 0..8u8 {
        let (client, daemon) = identities();
        let peer = Peer::new(daemon.clone(), client.public().noise_public);
        let mut config = config(&client, &daemon, None);
        config.session_id = [seed + 100; SESSION_ID_LEN];
        let mut peer = peer;
        peer.session_id = config.session_id;
        let mut harness = Harness::start(config, &[TransportPathKind::Relay], peer);
        harness.establish();
        let relay = harness.active();
        // Earlier failures grew the backoff; a restart does not use it.
        harness.engine.on_path_closed(relay, harness.now);
        harness.down.insert(relay);
        harness.advance(harness.now + 20_000);
        harness.down.remove(&relay);
        tick_until(&mut harness, 6_000, |h| {
            h.engine.active_path() == Some(relay)
        });

        let restarted_at = harness.now;
        let before = harness.redials.len();
        let effects = harness.engine.on_path_restarting(relay, harness.now);
        assert!(effects.iter().any(|effect| matches!(
            effect,
            Effect::Status(status) if status.detail.as_deref() == Some(RELAY_RESTARTING_DETAIL)
        )));
        harness.apply(effects, harness.now);
        tick_until(&mut harness, 3_100, |h| h.redials.len() > before);
        let waited = harness.redials[before].0 - restarted_at;
        assert!(waited <= 3_025, "re-dialed after {waited} ms");
    }
}

#[test]
fn a_withdrawn_path_leaves_selection_and_status() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Direct, TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    harness.advance(harness.now + 300);
    let direct = harness.paths[0];
    let relay = harness.paths[1];
    assert_eq!(harness.active(), direct);
    let effects = harness.engine.remove_path(direct, harness.now);
    harness.apply(effects, harness.now);
    assert_eq!(harness.active(), relay, "the session fails over at once");
    let status = harness.engine.status();
    assert_eq!(status.candidates.len(), 1);
    assert!(
        status
            .candidates
            .iter()
            .all(|path| path.endpoint != "path-0")
    );

    // A path added later is dialed and used like any other.
    let added = harness.engine.add_path(PathSpec {
        kind: TransportPathKind::Tailscale,
        endpoint: "path-new".into(),
    });
    let effects = harness
        .engine
        .on_path_open(added, harness.now)
        .expect("open");
    harness.apply(effects, harness.now);
    harness.advance(harness.now + 500);
    assert_eq!(harness.active(), added);
}

#[test]
fn losing_ticketless_opens_on_a_first_connect_do_not_end_the_session() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[
            TransportPathKind::Direct,
            TransportPathKind::Tailscale,
            TransportPathKind::Relay,
        ],
        peer,
    );
    // All three handshakes finish before the first Welcome, so every path
    // sends a ticketless Open; the daemon takes the first and drops the
    // others. Those are not refusals of a ticket.
    let mut effects = Vec::new();
    for path in harness.paths.clone() {
        effects.extend(harness.engine.on_path_open(path, 0).expect("open"));
    }
    harness.apply(effects, 0);
    assert!(harness.engine.is_established());
    let dropped = harness
        .paths
        .iter()
        .filter(|path| harness.engine.path_state(**path) == Some(TransportPathState::Failed))
        .count();
    assert_eq!(dropped, 2, "the race must actually drop the losing Opens");
    harness.advance(harness.now + 2_000);
    assert!(harness.closed.is_none());
    assert_eq!(harness.state(), TransportSessionState::Online);
    // The dropped paths come back on their re-dial, now carrying the ticket.
    harness.advance(harness.now + 1_000);
    for path in harness.paths.clone() {
        assert!(
            matches!(
                harness.engine.path_state(path),
                Some(TransportPathState::Ready | TransportPathState::Active)
            ),
            "path {path} did not come back"
        );
    }
}

#[test]
fn a_flapping_standby_never_ends_a_session_another_path_carries() {
    for restart in [false, true] {
        let (client, daemon) = identities();
        let peer = Peer::new(daemon.clone(), client.public().noise_public);
        let mut harness = Harness::start(
            config(&client, &daemon, None),
            &[TransportPathKind::Direct, TransportPathKind::Relay],
            peer,
        );
        harness.establish();
        harness.advance(harness.now + 300);
        let direct = harness.paths[0];
        let relay = harness.paths[1];
        assert_eq!(harness.active(), direct);

        // The relay standby keeps closing right after its Open (a resume with
        // the ticket), twice and more.
        harness.peer.drop_open_on.insert(relay);
        for _ in 0..3 {
            let effects = if restart {
                harness.engine.on_path_restarting(relay, harness.now)
            } else {
                harness.engine.on_path_closed(relay, harness.now)
            };
            harness.apply(effects, harness.now);
            harness.advance(harness.now + 6_000);
        }
        assert!(harness.closed.is_none(), "restart={restart}");
        assert_eq!(harness.active(), direct);
        assert_eq!(harness.state(), TransportSessionState::Online);
        assert!(
            harness
                .redials
                .iter()
                .filter(|(_, id)| *id == relay)
                .count()
                >= 3
        );

        // Once the relay stops flapping it is a standby again.
        harness.peer.drop_open_on.clear();
        harness.advance(harness.now + 31_000);
        assert!(matches!(
            harness.engine.path_state(relay),
            Some(TransportPathState::Ready)
        ));
    }
}

#[test]
fn a_standby_relay_restart_says_nothing_while_another_path_carries_the_session() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Direct, TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    harness.advance(harness.now + 300);
    let relay = harness.paths[1];
    let effects = harness.engine.on_path_restarting(relay, harness.now);
    assert!(effects.iter().all(|effect| !matches!(
        effect,
        Effect::Status(status) if status.detail.as_deref() == Some(RELAY_RESTARTING_DETAIL)
    )));
    harness.apply(effects, harness.now);
    assert_eq!(harness.state(), TransportSessionState::Online);
}

#[test]
fn one_outage_before_welcome_retries_with_the_same_saved_ticket() {
    let (client, daemon) = identities();
    let ticket = rein_transport::session::ResumeTicket {
        session_id: CLIENT_SESSION,
        token: DAEMON_TOKEN,
    };
    // A network change can close both routes together. Even within one
    // clock tick, only a new Open after those closes is a second attempt.
    for kinds in [
        &[TransportPathKind::Direct][..],
        &[TransportPathKind::Direct, TransportPathKind::Relay][..],
    ] {
        let mut peer = Peer::new(daemon.clone(), client.public().noise_public);
        peer.withhold_welcome = true;
        let mut harness = Harness::start(config(&client, &daemon, Some(ticket)), kinds, peer);
        for path in harness.paths.clone() {
            let effects = harness.engine.on_path_open(path, 0).unwrap();
            harness.apply(effects, 0);
        }
        assert!(!harness.engine.is_established());
        harness.peer.withhold_welcome = false;
        for path in harness.paths.clone() {
            let retry = harness.engine.on_path_closed(path, 1);
            assert_eq!(harness.engine.state(), TransportSessionState::Connecting);
            assert_eq!(harness.engine.ticket(), Some(ticket));
            harness.apply(retry, 1);
        }
        assert_eq!(harness.redials, vec![(1, *harness.paths.last().unwrap())]);
        assert!(harness.engine.is_established());
        assert_eq!(harness.engine.ticket(), Some(ticket));
    }
}

#[test]
fn a_path_that_never_sent_open_fails_last_after_two_silent_closes() {
    let (client, daemon) = identities();
    let ticket = rein_transport::session::ResumeTicket {
        session_id: CLIENT_SESSION,
        token: DAEMON_TOKEN,
    };
    for retry_connects in [true, false] {
        let mut peer = Peer::new(daemon.clone(), client.public().noise_public);
        peer.withhold_welcome = true;
        let mut harness = Harness::start(
            config(&client, &daemon, Some(ticket)),
            &[
                TransportPathKind::Direct,
                TransportPathKind::Relay,
                TransportPathKind::Direct,
            ],
            peer,
        );
        let opened = harness.paths[..2].to_vec();
        for &path in &opened {
            let effects = harness.engine.on_path_open(path, 0).unwrap();
            harness.apply(effects, 0);
        }
        for &path in &opened {
            let effects = harness.engine.on_path_closed(path, 1);
            harness.apply(effects, 1);
        }
        assert!(harness.redials.is_empty());
        harness.allow_close = true;
        harness.peer.withhold_welcome = false;
        harness.peer.drop_on_open = true;
        if !retry_connects {
            harness.down.extend(opened.iter().copied());
        }
        let effects = harness.engine.on_path_closed(harness.paths[2], 2);
        harness.apply(effects, 2);
        assert_eq!(harness.redials.len(), 1);
        assert!(opened.contains(&harness.redials[0].1));
        if retry_connects {
            assert_eq!(harness.closed.as_deref(), Some(SESSION_EXPIRED_REASON));
        } else {
            assert_eq!(harness.closed, None);
            assert_eq!(harness.engine.ticket(), Some(ticket));
            assert_eq!(harness.state(), TransportSessionState::Offline);
        }
    }
}

#[test]
fn an_older_daemon_refusing_the_only_path_twice_before_welcome_expires_the_ticket() {
    let (client, daemon) = identities();
    let mut peer = Peer::new(daemon.clone(), client.public().noise_public);
    peer.drop_on_open = true;
    let mut config = config(&client, &daemon, None);
    config.resume = Some(rein_transport::session::ResumeTicket {
        session_id: CLIENT_SESSION,
        token: [0x11; TOKEN_LEN],
    });
    let mut harness = Harness::start(config, &[TransportPathKind::Direct], peer);
    harness.allow_close = true;
    let path = harness.paths[0];
    let effects = harness.engine.on_path_open(path, 0).expect("open");
    harness.apply(effects, 0);
    assert_eq!(harness.redials.len(), 1, "try the ticket twice, never loop");
    assert_eq!(
        harness.closed.as_deref(),
        Some(SESSION_EXPIRED_REASON),
        "otherwise every later attempt presents the same stale ticket"
    );
}

/// A wake on a session whose only path may have died while the device slept,
/// then a replacement socket opened on the same route `replace_after` ms
/// later (ADR-113). `old_rtt` is how long the old socket takes to answer, or
/// `None` when it died silently. A frame is sent just before the wake, so it
/// is in flight on the old socket when the race starts. Returns the harness,
/// the old path, the replacement, and the virtual ms from the wake until the
/// session first had a path that answered.
fn race_after_wake(old_rtt: Option<u64>, replace_after: u64) -> (Harness, PathId, PathId, u64) {
    let (mut harness, old) = single_path_harness(TransportPathKind::Direct);
    harness.advance(harness.now + 300);
    match old_rtt {
        Some(rtt) => {
            harness.delays.insert(old, rtt);
        }
        None => {
            harness.down.insert(old);
        }
    }
    harness.send("in-flight");
    let woke = harness.now;
    let effects = harness.engine.redial_now(woke);
    harness.apply(effects, woke);
    harness.advance(woke + replace_after);
    let replacement = harness.engine.add_path(PathSpec {
        kind: TransportPathKind::Direct,
        endpoint: "path-0".into(),
    });
    harness.delays.insert(replacement, 5);
    let effects = harness
        .engine
        .on_path_open(replacement, harness.now)
        .expect("open replacement");
    harness.apply(effects, harness.now);
    let answered = |h: &Harness| {
        h.engine.active_path() == Some(replacement)
            || (h.engine.active_path() == Some(old) && h.peer_texts() == vec!["in-flight"])
    };
    let mut waited = harness.now - woke;
    while !answered(&harness) {
        assert!(waited <= 5_000, "no path answered within 5 s of the wake");
        harness.tick(harness.now + 5);
        waited = harness.now - woke;
    }
    (harness, old, replacement, waited)
}

#[test]
fn a_replacement_beside_a_silently_dead_socket_takes_over_once_it_answers() {
    let (mut harness, old, replacement, waited) = race_after_wake(None, 150);
    assert_eq!(harness.active(), replacement);
    assert!(
        waited < 250,
        "the replacement took over {waited} ms after the wake, not at the wake deadline"
    );
    // The frame the dead socket swallowed arrives once, over the replacement.
    harness.advance(harness.now + 200);
    assert_eq!(harness.peer_texts(), vec!["in-flight"]);
    // The old socket still owes its wake probe and fails when that runs out.
    harness.advance(harness.now + 1_500);
    assert_ne!(
        harness.engine.path_state(old),
        Some(TransportPathState::Active)
    );
    assert_eq!(harness.active(), replacement);
    assert_eq!(harness.peer_texts(), vec!["in-flight"]);
}

#[test]
fn an_old_socket_answering_before_the_replacement_keeps_the_session() {
    // The old socket answers 140 ms after the wake; the replacement is only
    // ready at about 160 ms, so the old one stays.
    let (mut harness, old, replacement, waited) = race_after_wake(Some(140), 150);
    assert_eq!(harness.active(), old);
    assert!(waited <= 160, "took {waited} ms");
    // The replacement joins as a standby; the old socket answered first, so
    // it carries on (the caller then withdraws the replacement).
    harness.advance(harness.now + 30);
    assert_eq!(harness.active(), old);
    assert_eq!(
        harness.engine.path_state(replacement),
        Some(TransportPathState::Ready)
    );
    let effects = harness.engine.remove_path(replacement, harness.now);
    harness.apply(effects, harness.now);
    harness.advance(harness.now + 2_000);
    assert_eq!(harness.active(), old);
    assert_eq!(harness.peer_texts(), vec!["in-flight"]);
}

#[test]
fn a_replacement_ready_before_a_slow_old_socket_answers_wins() {
    // The old socket would answer at 200 ms; the replacement is ready first.
    let (mut harness, _old, replacement, waited) = race_after_wake(Some(200), 150);
    assert_eq!(harness.active(), replacement);
    assert!(waited < 200, "took {waited} ms");
    // The old socket's late copy of the frame is not delivered twice.
    harness.advance(harness.now + 1_000);
    assert_eq!(harness.peer_texts(), vec!["in-flight"]);
}

/// Drives the harness only at the engine's own deadlines, the way a caller
/// that sleeps until `next_deadline` does. Returns how many ticks ran.
fn run_on_deadlines(harness: &mut Harness, until: u64) -> usize {
    let mut ticks = 0;
    loop {
        let next = harness
            .engine
            .next_deadline(harness.now)
            .expect("an open session always has a deadline");
        assert!(next >= harness.now, "deadline in the past");
        if next > until {
            harness.now = until;
            harness.pump(until);
            return ticks;
        }
        // Deliver what lands before the deadline first, as a socket would.
        harness.pump(next);
        let next = harness.engine.next_deadline(harness.now.max(next)).unwrap();
        harness.tick(next.max(harness.now));
        ticks += 1;
        assert!(ticks < 100_000, "the engine never went quiet");
    }
}

#[test]
fn an_idle_session_pings_its_active_path_only_when_silent_and_standbys_rarely() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Direct, TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    let direct = harness.active();
    let relay = *harness.paths.iter().find(|id| **id != direct).unwrap();
    harness.peer.pings.clear();
    let start = harness.now;
    harness.advance(start + 60_000);
    let config = EngineConfig::new(CLIENT_SESSION, client.clone(), [1; 32]);
    let active_pings = harness.peer.pings.get(&direct).copied().unwrap_or(0);
    let standby_pings = harness.peer.pings.get(&relay).copied().unwrap_or(0);
    // Every 250 ms on each path used to be 240 pings a minute per path.
    let active_budget =
        (60_000 / config.active_probe_after(TransportPathKind::Direct)) as usize + 1;
    let standby_budget = (60_000 / config.standby_probe_interval_ms) as usize + 1;
    assert!(
        active_pings <= active_budget,
        "active path pinged {active_pings} times in a minute, budget {active_budget}"
    );
    assert!(
        standby_pings <= standby_budget,
        "standby pinged {standby_pings} times in a minute, budget {standby_budget}"
    );
    // Still warm: both paths answered recently and the session never moved.
    assert_eq!(harness.active(), direct);
    assert_eq!(
        harness.engine.path_state(relay),
        Some(TransportPathState::Ready)
    );
}

#[test]
fn traffic_on_the_active_path_replaces_its_pings() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    let relay = harness.active();
    harness.advance(harness.now + 100);
    harness.peer.pings.clear();
    let start = harness.now;
    // A frame every 200 ms, each acknowledged by the daemon.
    let mut index = 0;
    while harness.now < start + 30_000 {
        harness.send(&format!("frame-{index}"));
        index += 1;
        harness.advance(harness.now + 200);
    }
    let pings = harness.peer.pings.get(&relay).copied().unwrap_or(0);
    let config = EngineConfig::new(CLIENT_SESSION, client.clone(), [1; 32]);
    // Only the RTT refresh remains.
    let budget = (30_000 / config.standby_probe_interval_ms) as usize + 1;
    assert!(
        pings <= budget,
        "{pings} pings on a busy path, budget {budget}"
    );
    assert_eq!(harness.peer_texts().len(), index);
}

#[test]
fn a_caller_sleeping_until_the_next_deadline_wakes_rarely_when_idle() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Direct, TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    harness.advance(harness.now + 100);
    let start = harness.now;
    let ticks = run_on_deadlines(&mut harness, start + 60_000);
    // A fixed 25 ms tick is 2,400 wake-ups a minute; one per ping plus the
    // odd ack is what is left.
    assert!(ticks <= 200, "{ticks} wake-ups in an idle minute");
    assert_eq!(harness.state(), TransportSessionState::Online);
}

#[test]
fn failover_driven_by_deadlines_alone_stays_under_two_seconds() {
    let (client, daemon) = identities();
    let mut peer = Peer::new(daemon.clone(), client.public().noise_public);
    peer.ack_data = false;
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Direct, TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    // Let the standby settle into its slow cadence first.
    let until = harness.now + 10_000;
    run_on_deadlines(&mut harness, until);
    let direct = harness.active();
    harness.delays.insert(direct, 60_000);
    harness.send("after the cut");
    let cut = harness.now;
    while harness.engine.active_path() == Some(direct) {
        let until = harness.now + 25;
        run_on_deadlines(&mut harness, until);
        assert!(harness.now - cut < 10_000, "never failed over");
    }
    let failover_ms = harness.now - cut;
    assert!(failover_ms < 2_000, "failover took {failover_ms} ms");
    // The promoted standby carries the frame and is not failed for having
    // been quiet between its slow pings.
    let until = harness.now + 5_000;
    run_on_deadlines(&mut harness, until);
    assert_eq!(harness.peer_texts(), vec!["after the cut".to_owned()]);
    assert_ne!(harness.engine.active_path(), Some(direct));
    assert_eq!(harness.state(), TransportSessionState::Online);
}

#[test]
fn a_standby_that_stops_answering_its_ping_is_failed_within_its_timeout() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Direct, TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    harness.advance(harness.now + 100);
    let direct = harness.active();
    let relay = *harness.paths.iter().find(|id| **id != direct).unwrap();
    harness.down.insert(relay);
    let cut = harness.now;
    harness.allow_close = false;
    while harness.engine.path_state(relay) == Some(TransportPathState::Ready) {
        harness.tick(harness.now + 25);
        assert!(harness.now - cut < 20_000, "dead standby never noticed");
    }
    let config = EngineConfig::new(CLIENT_SESSION, client.clone(), [1; 32]);
    let bound =
        config.standby_probe_interval_ms + config.path_timeout_for(TransportPathKind::Relay) + 100;
    assert!(
        harness.now - cut <= bound,
        "standby failed after {} ms, bound {bound}",
        harness.now - cut
    );
    assert_eq!(harness.active(), direct);
}

#[test]
fn a_dead_standby_promoted_after_the_active_path_fails_is_caught_within_the_wake_bound() {
    let (client, daemon) = identities();
    let peer = Peer::new(daemon.clone(), client.public().noise_public);
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Direct, TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    let direct = harness.active();
    let relay = *harness.paths.iter().find(|id| **id != direct).unwrap();
    // Let the relay answer one slow standby ping, then die silently.
    harness.advance(harness.now + 3_100);
    harness.down.insert(relay);
    harness.advance(harness.now + 1_500);
    // Now the LAN path goes silent too.
    harness.delays.insert(direct, 60_000);
    let mut guard = 0;
    while harness.engine.active_path() == Some(direct) {
        harness.tick(harness.now + 25);
        guard += 1;
        assert!(guard < 400, "the LAN path never failed");
    }
    // The relay was quiet for longer than an active path may be: it is
    // probed at once on promotion and must answer like a wake probe, instead
    // of being trusted for its whole 4 s timeout.
    let promoted = harness.now;
    while harness.engine.path_state(relay) != Some(TransportPathState::Failed) {
        harness.tick(harness.now + 25);
        assert!(
            harness.now - promoted < 10_000,
            "the dead standby was never noticed"
        );
    }
    let config = EngineConfig::new(CLIENT_SESSION, client.clone(), [1; 32]);
    let waited = harness.now - promoted;
    assert!(
        waited <= config.wake_probe_timeout_ms + 100,
        "a dead promoted standby took {waited} ms to notice"
    );
    assert_eq!(harness.state(), TransportSessionState::Degraded);
}

#[test]
fn a_promoted_standby_that_answers_keeps_the_session() {
    let (client, daemon) = identities();
    let mut peer = Peer::new(daemon.clone(), client.public().noise_public);
    peer.ack_data = true;
    let mut harness = Harness::start(
        config(&client, &daemon, None),
        &[TransportPathKind::Direct, TransportPathKind::Relay],
        peer,
    );
    harness.establish();
    let direct = harness.active();
    let relay = *harness.paths.iter().find(|id| **id != direct).unwrap();
    harness.advance(harness.now + 4_600);
    harness.delays.insert(direct, 60_000);
    // The relay is alive but slow, well inside its own timeout.
    harness.delays.insert(relay, 400);
    harness.send("over the relay");
    let mut guard = 0;
    while harness.engine.active_path() != Some(relay) {
        harness.tick(harness.now + 25);
        guard += 1;
        assert!(guard < 400, "never failed over");
    }
    harness.advance(harness.now + 6_000);
    assert_eq!(harness.engine.active_path(), Some(relay));
    assert_eq!(harness.peer_texts(), vec!["over the relay".to_owned()]);
}
