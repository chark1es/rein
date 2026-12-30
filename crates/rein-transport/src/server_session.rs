//! Daemon-side session state.
//!
//! The daemon does not choose paths; it accepts a Noise handshake on whichever
//! path a client dials and attaches it to the logical session named in the
//! packet header. The session layer, not the socket, owns sequence numbers, so
//! a client that switches from LAN to relay resumes the same stream instead of
//! starting a new one.
//!
//! This module is pure (no async, no clock reads) so it compiles for wasm and
//! can be exercised without sockets; [`crate::server`] wraps it in the axum
//! connection loop.

use std::collections::{BTreeMap, BTreeSet, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};

use subtle::ConstantTimeEq;

use crate::engine::PathId;
use crate::keys::{DeviceIdentity, KEY_LEN};
use crate::noise::{Handshake, HandshakeConfig, NoiseError, RekeyLimits, SecureChannel};
use crate::session::{AppFrame, Incoming, IncomingKind, Outgoing, SessionError, SessionLayer};
use crate::wire::{Control, OpenMode, RejectReason, SessionId, TOKEN_LEN};

/// Lower bound on the retransmit timeout for a measured path.
const MIN_RTO_MS: u64 = 250;

/// The retransmit timeout before the first round trip is measured (RFC 6298).
const INITIAL_RTO_MS: u64 = 1_000;

/// The longest retransmit timeout. A full window over a very slow link takes
/// about this long to be acknowledged.
const MAX_RTO_MS: u64 = 60_000;

// At 64 kbit/s one fragment from each of two machines sharing a socket
// takes about 16 s. Leave room for the round trip and wire overhead inside
// the 25 s thread deadline. Only grow after prompt bulk delivery.
const INITIAL_RELAY_BYTES: usize = 64 * 1024;
const MAX_RELAY_BYTES: usize = 512 * 1024;

/// When unacknowledged records are sent again (ADR-293).
///
/// A timeout shorter than the round trip only lengthens the queue. A
/// session sequence gap can be repaired on a working path. Loss of a
/// sealed packet instead breaks that ordered Noise stream and the next
/// path resumes from the peer's authenticated receive position.
#[derive(Debug)]
pub(crate) struct Retransmit {
    rto_ms: u64,
    /// Smoothed round trip and its mean deviation.
    rtt: Option<(u64, u64)>,
    /// Last sequence, send time and payload bytes through the timed batch.
    timed: Option<(u64, u64, usize)>,
    relay_bytes: usize,
    /// Small replies measure path delay. Bulk replies also pay for the
    /// bytes they carried and any earlier bytes still in flight.
    min_rtt_ms: Option<u64>,
    delivery_bytes_per_ms: Option<u64>,
    /// Whether this path uses the smaller relay flight.
    relay: bool,
    /// Last cumulative progress without a gap on this path.
    progress_ms: u64,
    /// Last send time and payload length on this path only.
    sent_at: BTreeMap<u64, (u64, usize)>,
    /// Relay records and bytes sent without cumulative progress or a probe.
    #[cfg(feature = "native")]
    since_probe: (usize, usize),
    /// Last sequence covered and the Ping's (nonce, send time). The
    /// native driver shares its nonce counter with path health probes.
    probes: VecDeque<(u64, (u64, u64))>,
    /// The client's last selective acknowledgement.
    selective: (u64, u32),
    /// A later record or a probe overtook this record on the ordered relay.
    missing: Option<u64>,
}

impl Retransmit {
    fn new(rto_ms: u64) -> Self {
        Self {
            rto_ms,
            rtt: None,
            timed: None,
            relay_bytes: INITIAL_RELAY_BYTES,
            min_rtt_ms: None,
            delivery_bytes_per_ms: None,
            relay: false,
            progress_ms: 0,
            sent_at: BTreeMap::new(),
            #[cfg(feature = "native")]
            since_probe: (0, 0),
            probes: VecDeque::new(),
            selective: (0, 0),
            missing: None,
        }
    }

    /// Notes what is about to be sent. `all` is a replay, not a timeout.
    fn on_send(&mut self, outgoing: &[Outgoing], all: bool, fresh: bool, now_ms: u64) {
        let Some(newest) = outgoing.last().map(|record| record.seq) else {
            return;
        };
        let retry = self.sent_at.contains_key(&outgoing[0].seq);
        for record in outgoing {
            self.sent_at
                .insert(record.seq, (now_ms, record.payload.len()));
        }
        // A gap can also be reported by a returning path before its
        // first send of the missing sequence.
        if retry || self.missing == Some(outgoing[0].seq) {
            self.missing = None;
            self.probes.clear();
        }
        if retry {
            // A cumulative ack cannot tell which copy arrived. Even a
            // retransmit earlier in the window can delay the timed record.
            self.timed = None;
            if !all && !self.relay {
                self.rto_ms = self.rto_ms.saturating_mul(2).min(MAX_RTO_MS);
            }
        }
        if fresh && !retry && self.timed.is_none() {
            let bytes = if self.relay {
                self.sent_at
                    .range(..=newest)
                    .map(|(_, &(_, len))| len)
                    .sum()
            } else {
                0
            };
            self.timed = Some((newest, now_ms, bytes));
        }
    }

    fn forget_through(&mut self, ack: u64) {
        while self
            .sent_at
            .first_key_value()
            .is_some_and(|(&seq, _)| seq <= ack)
        {
            self.sent_at.pop_first();
        }
        self.probes.retain(|&(through, _)| through > ack);
    }

    fn relay_limit(&self) -> Option<usize> {
        self.relay.then_some(self.relay_bytes)
    }

    /// Compare delivery with the time to transfer that many bytes at the
    /// observed rate. Comparing a full record directly with an idle ping
    /// would treat its own transmission as congestion.
    fn observe_delivery(&mut self, sample: u64, bytes: usize) {
        if !self.relay {
            return;
        }
        if sample > 2_000 {
            self.relay_bytes = INITIAL_RELAY_BYTES;
            self.delivery_bytes_per_ms = None;
            return;
        }
        if bytes < 32 * 1024 {
            let previous = self.min_rtt_ms;
            self.min_rtt_ms = Some(previous.map_or(sample, |best| best.min(sample)));
            if previous != self.min_rtt_ms {
                self.delivery_bytes_per_ms = None;
            }
            return;
        }

        let base = self.min_rtt_ms.unwrap_or(0);
        let bytes = bytes as u64;
        let transfer = sample.saturating_sub(base).max(1);
        let rate = (bytes / transfer).max(1);
        if let Some(previous) = self.delivery_bytes_per_ms {
            let expected = base + bytes.div_ceil(previous);
            if sample > expected + (base / 2).max(250) {
                self.relay_bytes = (self.relay_bytes / 2).max(INITIAL_RELAY_BYTES);
                self.delivery_bytes_per_ms = Some(rate);
                return;
            }
        }
        self.delivery_bytes_per_ms = Some(rate);
        if bytes < sample * 32 {
            return;
        }
        // Aim for a round trip of bytes plus a fragment to keep the pipe
        // busy. Without a small reply for a baseline, grow one step at a time.
        let target = self.min_rtt_ms.map_or(MAX_RELAY_BYTES, |rtt| {
            let fragments = (rtt * rate).div_ceil(INITIAL_RELAY_BYTES as u64).max(1);
            ((fragments + 1) * INITIAL_RELAY_BYTES as u64).min(MAX_RELAY_BYTES as u64) as usize
        });
        self.relay_bytes = (self.relay_bytes + INITIAL_RELAY_BYTES).min(target);
    }

    fn age_window(&mut self, now_ms: u64) {
        if !self.relay {
            return;
        }
        let idle = now_ms.saturating_sub(self.progress_ms);
        if idle >= 30_000 {
            self.relay_bytes = self.relay_bytes.min(if idle >= 60_000 {
                INITIAL_RELAY_BYTES
            } else {
                2 * INITIAL_RELAY_BYTES
            });
            self.min_rtt_ms = None;
            self.delivery_bytes_per_ms = None;
        }
    }

    fn observe_rtt(&mut self, sample: u64) {
        let sample = sample.clamp(1, MAX_RTO_MS);
        let (rtt, deviation) = match self.rtt {
            None => (sample, sample / 2),
            Some((rtt, deviation)) => (
                (rtt * 7 + sample) / 8,
                (deviation * 3 + rtt.abs_diff(sample)) / 4,
            ),
        };
        self.rtt = Some((rtt, deviation));
        self.rto_ms = (rtt + deviation * 4).clamp(MIN_RTO_MS, MAX_RTO_MS);
    }

    /// Notes an acknowledgement of everything up to `ack`, and of the later
    /// records in `ack_bits`.
    pub(crate) fn on_ack(&mut self, ack: u64, ack_bits: u32, now_ms: u64, advanced: bool) {
        if let Some((seq, sent_ms, bytes)) = self.timed
            && seq <= ack
        {
            self.timed = None;
            let sample = now_ms.saturating_sub(sent_ms);
            self.observe_delivery(sample, bytes);
            self.observe_rtt(sample);
        }
        if advanced {
            self.forget_through(ack);
            self.missing = None;
            #[cfg(feature = "native")]
            {
                self.since_probe = (0, 0);
            }
            // Back off only while stuck on the same gap. A run of missing
            // records must not inherit the previous record's exponential wait.
            if let Some((rtt, deviation)) = self.rtt {
                self.rto_ms = (rtt + deviation * 4).clamp(MIN_RTO_MS, MAX_RTO_MS);
            }
            if ack_bits == 0 {
                self.progress_ms = now_ms;
            }
        }
        // Later session records arrived without the one after `ack`.
        // Do not wait out a long timeout to fill the gap, but
        // give the copy time to arrive before sending another.
        let new_gap = ack_bits != 0 && (self.selective.1 == 0 || self.selective.0 != ack);
        if new_gap {
            self.note_gap(ack);
        }
        if ack >= self.selective.0 {
            self.selective = (ack, ack_bits);
        }
    }

    fn note_gap(&mut self, ack: u64) {
        self.missing = ack.checked_add(1);
        self.relay_bytes = INITIAL_RELAY_BYTES;
        if !self.relay {
            let rtt = self.rtt.map_or(INITIAL_RTO_MS, |(rtt, _)| rtt);
            self.rto_ms = self.rto_ms.min(rtt.clamp(MIN_RTO_MS, INITIAL_RTO_MS));
        }
    }

    /// On an ordered relay, elapsed time alone is never evidence of loss.
    /// Ask for the receive position instead. Back off lost probes but keep
    /// their deadlines inside the client's quiet-path budget.
    fn probe_due_at(&self, oldest: Option<u64>) -> Option<u64> {
        let seq = oldest?;
        if !self.relay || self.missing == Some(seq) {
            return None;
        }
        let mut from = self.sent_at.get(&seq)?.0.max(self.progress_ms);
        let mut wait = self.rto_ms.clamp(500, 5_000);
        for &(through, (_, sent)) in &self.probes {
            if through >= seq {
                from = from.max(sent);
                wait = (wait * 2).min(10_000);
            }
        }
        Some(from.saturating_add(wait))
    }

    /// The first send on this path is due immediately, even if a competing
    /// path sent this sequence. A return to a known path keeps its timing.
    fn due_at(&self, record: &Outgoing, oldest: Option<u64>) -> Option<u64> {
        let seq = record.seq;
        if self.is_held(seq) {
            return None;
        }
        let Some(&(sent_ms, _)) = self.sent_at.get(&seq) else {
            return Some(0);
        };
        if self.relay {
            // Only a selective acknowledgement or a matching Pong can
            // trigger a repair. Never duplicate the rest of the window.
            return (Some(seq) == oldest && self.missing == Some(seq))
                .then(|| sent_ms.saturating_add(MIN_RTO_MS));
        }
        Some(sent_ms.max(self.progress_ms).saturating_add(self.rto_ms))
    }

    #[cfg(feature = "native")]
    pub(crate) fn native_relay(rtt: Option<u32>) -> Self {
        let mut timing = Self::new(INITIAL_RTO_MS);
        timing.relay = true;
        if let Some(ms) = rtt {
            timing.observe_rtt(u64::from(ms));
        }
        timing
    }

    fn sendable(&mut self, layer: &mut SessionLayer, now_ms: u64, all: bool) -> Vec<Outgoing> {
        self.age_window(now_ms);
        let oldest = layer.oldest_unacked();
        let (outgoing, fresh) = layer.server_sendable(self.relay_limit(), now_ms, |record| {
            if all {
                Some(0)
            } else {
                self.due_at(record, oldest)
            }
        });
        self.on_send(&outgoing, all, fresh, now_ms);
        outgoing
    }

    /// A browser pacing a long upload can run out of engine time for a bare
    /// ack. A Ping elicits an immediate Pong with its current receive position
    /// even if its clock is stopped. Ask after 32 KiB or 48 records
    /// without progress, after a repair, or on timeout.
    #[cfg(feature = "native")]
    pub(crate) fn send_batch(
        &mut self,
        layer: &mut SessionLayer,
        now_ms: u64,
        all: bool,
        nonce: Option<u64>,
    ) -> (Vec<Outgoing>, Option<Control>) {
        let retries = layer.retransmits();
        let outgoing = self.sendable(layer, now_ms, all);
        if !self.relay {
            return (outgoing, None);
        }
        self.since_probe.0 += outgoing.len();
        self.since_probe.1 += outgoing.iter().map(|r| r.payload.len()).sum::<usize>();
        let timeout = self
            .probe_due_at(layer.oldest_unacked())
            .is_some_and(|at| at <= now_ms);
        let repair = !all && layer.retransmits() > retries;
        if !timeout && !repair && self.since_probe.0 < 48 && self.since_probe.1 < 32 * 1024 {
            return (outgoing, None);
        }
        let Some((&through, _)) = self.sent_at.last_key_value() else {
            return (outgoing, None);
        };
        self.since_probe = (0, 0);
        // A delayed Pong can arrive after another probe. Bound the history
        // even when every probe on a stalled path is lost.
        if self.probes.len() == 8 {
            self.probes.pop_front();
        }
        let nonce = nonce.unwrap_or(through);
        self.probes.push_back((through, (nonce, now_ms)));
        (
            outgoing,
            Some(Control::Ping {
                nonce,
                sent_ms: now_ms,
            }),
        )
    }

    /// A control reply carries the same authenticated acknowledgement as a
    /// data record. Unlike data it must never promote a standby path.
    #[cfg(feature = "native")]
    pub(crate) fn on_pong(
        &mut self,
        layer: &mut SessionLayer,
        ack: u64,
        bits: u32,
        probe: (u64, u64),
        now_ms: u64,
    ) {
        if !self.relay || ack < layer.peer_ack() || ack >= layer.next_seq() {
            return;
        }
        let Some(index) = self
            .probes
            .iter()
            .position(|&(_, pending)| pending == probe)
        else {
            return;
        };
        let through = self.probes[index].0;
        self.probes.drain(..=index);
        // The echo uniquely identifies this Ping even if a payload was
        // retransmitted. Take only one sample from the same exchange.
        let (_, sent_ms) = probe;
        if let Some((seq, start, bytes)) = self.timed
            && seq <= ack
        {
            self.timed = None;
            self.observe_delivery(now_ms.saturating_sub(start), bytes);
        }
        self.observe_rtt(now_ms.saturating_sub(sent_ms));
        self.on_ack(ack, bits, now_ms, ack > layer.peer_ack());
        layer.apply_peer_position(ack + 1);
        if through > ack {
            self.note_gap(ack);
        }
    }

    /// When a retransmit or a coalesced acknowledgement is next due, so a
    /// path task sleeps until then instead of waking on a fixed tick.
    pub(crate) fn next_deadline(&self, layer: &SessionLayer, ack_delay_ms: u64) -> Option<u64> {
        let oldest = layer.oldest_unacked();
        let data = layer.server_deadline(self.relay_limit(), ack_delay_ms, |record| {
            self.due_at(record, oldest)
        });
        data.into_iter().chain(self.probe_due_at(oldest)).min()
    }

    /// Whether the client already holds `seq`, waiting for an earlier record.
    fn is_held(&self, seq: u64) -> bool {
        let (ack, bits) = self.selective;
        seq.checked_sub(ack)
            .and_then(|distance| distance.checked_sub(2))
            .is_some_and(|offset| offset < 32 && bits & (1u32 << offset) != 0)
    }
}

/// Daemon policy for accepting a device key.
#[derive(Clone, Debug, Default)]
pub struct PairingPolicy {
    allowed: BTreeSet<[u8; KEY_LEN]>,
    revoked: VecDeque<[u8; KEY_LEN]>,
    allow_psk_pairing: bool,
}

impl PairingPolicy {
    /// Older removals fall back to NotPaired. Neither refusal grants access.
    pub const RECENT_REVOCATIONS: usize = 128;

    /// Builds a policy from the persisted allowlist.
    pub fn new(allowed: impl IntoIterator<Item = [u8; KEY_LEN]>) -> Self {
        Self {
            allowed: allowed.into_iter().collect(),
            revoked: VecDeque::new(),
            allow_psk_pairing: false,
        }
    }

    /// Allows an unknown device to pair when it proves possession of the
    /// one-time PSK from the pairing payload.
    pub fn allow_psk_pairing(mut self, allow: bool) -> Self {
        self.allow_psk_pairing = allow;
        self
    }

    /// Opens or closes PSK pairing in place.
    ///
    /// A live one-time secret must open the window, and losing that secret
    /// (consumed, rotated or expired) must close it again. Callers that mutate
    /// a policy at runtime use this rather than rebuilding it.
    pub fn set_psk_pairing(&mut self, allow: bool) {
        self.allow_psk_pairing = allow;
    }

    /// Rejects a device key until it pairs again with a new one-time secret.
    pub fn revoke(&mut self, key: [u8; KEY_LEN]) {
        self.unpair(key);
        if self.revoked.len() == Self::RECENT_REVOCATIONS {
            self.revoked.pop_front();
        }
        self.revoked.push_back(key);
    }

    /// Ends a grant without implying somebody explicitly removed the device.
    pub fn unpair(&mut self, key: [u8; KEY_LEN]) {
        self.allowed.remove(&key);
        self.revoked.retain(|old| old != &key);
    }

    /// Whether this key was explicitly removed and has not paired again.
    pub fn is_revoked(&self, key: &[u8; KEY_LEN]) -> bool {
        self.revoked.contains(key)
    }

    /// Adds a device key to the allowlist.
    pub fn allow(&mut self, key: [u8; KEY_LEN]) {
        self.revoked.retain(|old| old != &key);
        self.allowed.insert(key);
    }

    /// Whether the key is currently allowed.
    pub fn is_allowed(&self, key: &[u8; KEY_LEN]) -> bool {
        self.allowed.contains(key)
    }

    /// Every device key currently allowed, in stable order.
    pub fn allowed_keys(&self) -> impl Iterator<Item = [u8; KEY_LEN]> + '_ {
        self.allowed.iter().copied()
    }

    /// Decides whether a completed handshake may attach.
    ///
    /// Returns `Ok(true)` when the device is newly paired through the PSK and
    /// the caller must persist it, `Ok(false)` when it was already known.
    ///
    /// `used_psk` only says the initiator *claimed* the PSK pattern. `IKpsk2`
    /// mixes the PSK into the responder's message 2, so message 1 proves
    /// nothing: `Ok(true)` is a provisional result, and the caller must see the
    /// first transport record decrypt before it consumes the secret or allows
    /// the device.
    pub fn authorize(&self, key: &[u8; KEY_LEN], used_psk: bool) -> Result<bool, RejectReason> {
        if self.allowed.contains(key) {
            return Ok(false);
        }
        if self.is_revoked(key) {
            // While a one-time secret is armed, a removed device may pair
            // again like a new one: it is asked for the secret, which it only
            // has when somebody here showed it a new code.
            return match (self.allow_psk_pairing, used_psk) {
                (true, true) => Ok(true),
                (true, false) => Err(RejectReason::NotPaired),
                (false, _) => Err(RejectReason::Revoked),
            };
        }
        if used_psk && self.allow_psk_pairing {
            return Ok(true);
        }
        Err(RejectReason::NotPaired)
    }
}

/// One path's daemon-side handshake and cipher.
pub struct ServerPath {
    session_id: SessionId,
    identity: DeviceIdentity,
    psk: Option<[u8; TOKEN_LEN]>,
    rekey: RekeyLimits,
    handshake: Option<Handshake>,
    channel: Option<SecureChannel>,
    device: Option<[u8; KEY_LEN]>,
}

impl ServerPath {
    /// Creates a path acceptor for `session_id`.
    pub fn new(
        session_id: SessionId,
        identity: DeviceIdentity,
        psk: Option<[u8; TOKEN_LEN]>,
        rekey: RekeyLimits,
    ) -> Self {
        Self {
            session_id,
            identity,
            psk,
            rekey,
            handshake: None,
            channel: None,
            device: None,
        }
    }

    /// Reads handshake message 1, checks `policy`, and returns its decrypted
    /// payload without writing message 2 yet so the server can prepare a
    /// piggybacked `Welcome` (or reject `SessionExpired`) before answering.
    pub fn read_handshake(
        &mut self,
        message: &[u8],
        policy: &PairingPolicy,
    ) -> Result<ServerHandshakeRead, NoiseError> {
        if self.handshake.is_none() {
            self.handshake = Some(Handshake::start_responder(&HandshakeConfig {
                session_id: &self.session_id,
                local_static: self.identity.noise_secret(),
                remote_static: None,
                psk: self.psk.as_ref(),
            })?);
        }
        let handshake = self.handshake.as_mut().expect("handshake exists");
        let payload = handshake.read_payload(message)?;
        let used_psk = handshake.used_psk();
        let mut newly_paired = false;
        if let Some(device) = handshake.remote_static() {
            match policy.authorize(&device, used_psk) {
                Ok(paired) => {
                    self.device = Some(device);
                    newly_paired = paired;
                }
                Err(reason) => {
                    self.handshake = None;
                    return Ok(ServerHandshakeRead::Rejected(reason));
                }
            }
        }
        let device = self.device.ok_or(NoiseError::MissingRemoteStatic)?;
        Ok(ServerHandshakeRead::Authorized {
            device,
            newly_paired,
            payload,
        })
    }

    /// Writes handshake message 2 carrying `payload` and transitions into
    /// transport mode.
    pub fn finish_handshake(&mut self, payload: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let mut handshake = self.handshake.take().ok_or(NoiseError::NotFinished)?;
        let reply = handshake
            .write_reply(payload)?
            .ok_or(NoiseError::NotFinished)?;
        let channel = handshake.into_channel(self.rekey)?;
        self.channel = Some(channel);
        Ok(reply)
    }

    /// Whether this path mixed in a pairing PSK (`IKpsk2`).
    pub fn used_psk(&self) -> bool {
        self.psk.is_some()
    }

    /// Feeds one handshake message.
    pub fn on_handshake(
        &mut self,
        message: &[u8],
        policy: &PairingPolicy,
    ) -> Result<ServerHandshakeStep, NoiseError> {
        if self.handshake.is_none() {
            self.handshake = Some(Handshake::start_responder(&HandshakeConfig {
                session_id: &self.session_id,
                local_static: self.identity.noise_secret(),
                remote_static: None,
                psk: self.psk.as_ref(),
            })?);
        }
        let handshake = self.handshake.as_mut().expect("handshake exists");
        let reply = handshake.read(message)?;
        let used_psk = handshake.used_psk();
        let mut newly_paired = false;
        if let Some(device) = handshake.remote_static() {
            match policy.authorize(&device, used_psk) {
                Ok(paired) => {
                    self.device = Some(device);
                    newly_paired = paired;
                }
                Err(reason) => {
                    self.handshake = None;
                    return Ok(ServerHandshakeStep::Rejected(reason));
                }
            }
        }
        if handshake.is_finished() {
            let handshake = self.handshake.take().expect("handshake exists");
            let channel = handshake.into_channel(self.rekey)?;
            let device = self.device.unwrap_or([0u8; KEY_LEN]);
            self.channel = Some(channel);
            return Ok(ServerHandshakeStep::Complete {
                device,
                newly_paired,
                reply,
            });
        }
        if newly_paired {
            let device = self.device.expect("authorised device exists");
            return Ok(ServerHandshakeStep::PairedThroughPsk { device, reply });
        }
        Ok(match reply {
            Some(reply) => ServerHandshakeStep::Reply(reply),
            None => ServerHandshakeStep::Waiting,
        })
    }

    /// Decrypts one record.
    pub fn open(&mut self, ciphertext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let channel = self.channel.as_mut().ok_or(NoiseError::NotFinished)?;
        channel.open(ciphertext)
    }

    /// Seals one record.
    pub fn seal(&mut self, plaintext: &[u8]) -> Result<Vec<u8>, NoiseError> {
        let channel = self.channel.as_mut().ok_or(NoiseError::NotFinished)?;
        channel.seal(plaintext)
    }

    /// The authenticated device key, once known.
    pub fn device(&self) -> Option<[u8; KEY_LEN]> {
        self.device
    }

    /// Whether the handshake finished.
    pub fn is_ready(&self) -> bool {
        self.channel.is_some()
    }

    /// Messages sent on this path, for tests.
    pub fn sent_messages(&self) -> u64 {
        self.channel.as_ref().map_or(0, SecureChannel::send_count)
    }
}

/// Outcome of reading handshake message 1 before writing message 2.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerHandshakeRead {
    /// The peer's static key passed policy; call [`ServerPath::finish_handshake`]
    /// with the optional message 2 payload.
    Authorized {
        /// The authenticated device key.
        device: [u8; KEY_LEN],
        /// True when the device matched the provisional one-time PSK path.
        newly_paired: bool,
        /// Decrypted message 1 payload (empty for 2.7.0 clients and `IKpsk2`).
        payload: Vec<u8>,
    },
    /// The device is not allowed.
    Rejected(RejectReason),
}

/// Outcome of one handshake message.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ServerHandshakeStep {
    /// Reply with this handshake message.
    Reply(Vec<u8>),
    /// A device paired with the one-time PSK; persist it, then continue.
    PairedThroughPsk {
        /// The new device's X25519 static public key.
        device: [u8; KEY_LEN],
        /// Handshake message to send to the peer, when this step produced one.
        reply: Option<Vec<u8>>,
    },
    /// The handshake is complete.
    Complete {
        /// The authenticated device key.
        device: [u8; KEY_LEN],
        /// True when the device just paired through the one-time PSK and the
        /// caller must persist it.
        newly_paired: bool,
        /// The final handshake message to send to the peer, when there is one.
        reply: Option<Vec<u8>>,
    },
    /// Nothing to send yet.
    Waiting,
    /// The device is not allowed.
    Rejected(RejectReason),
}

/// One logical session as the daemon tracks it.
pub struct ServerSession {
    /// Session id from the packet header.
    pub session_id: SessionId,
    /// Resume token. Compared in constant time.
    pub token: [u8; TOKEN_LEN],
    /// Authenticated device key, once a path has completed the handshake.
    pub device: Option<[u8; KEY_LEN]>,
    /// Reliability state shared by every attached path.
    pub layer: SessionLayer,
    /// Path currently used for outbound frames.
    pub active_path: Option<PathId>,
    /// Every attached path.
    pub attached: BTreeSet<PathId>,
    /// Creation time on the daemon's monotonic clock.
    pub created_ms: u64,
    /// Last authenticated record on any path, health probes included (see
    /// [`ServerSession::mark_seen`]). The resume grace counts from here, so
    /// narrowing this to application frames evicts idle devices on resume.
    pub last_seen_ms: u64,
    /// Client engine instance currently owning this logical session (ADR-178).
    ///
    /// `None` for sessions opened by legacy 2.7.0 peers that omit `OpenMode`.
    engine_id: Option<u64>,
    /// Application frames committed to the receiver, across engine resets.
    /// Updated under the attachment lock so a takeover has an exact boundary.
    #[cfg(feature = "native")]
    pub(crate) delivered_frames: u64,
    /// A 2.7.0 engine that is not this session's owner presented its ticket
    /// and was sent away to a session of its own. The ticket's keeper has
    /// moved on, so the session ends with its last path instead of waiting
    /// out the resume grace. A path that attaches after all clears it.
    #[cfg(feature = "native")]
    pub(crate) superseded: bool,
    /// Whether the engine attached last said it inflates compressed frames
    /// (ADR-211). Shared with the application's sender, which compresses
    /// bulk frames only while it is set; written only under the session
    /// lock, as a path attaches.
    peer_inflates: Arc<AtomicBool>,
    /// Retransmit timing on the active path.
    retransmit: Retransmit,
    /// Timing and send positions of attached but inactive paths.
    standby: BTreeMap<PathId, Retransmit>,
}

/// Where a session stood just before the daemon answered a 2.7.0 handshake.
///
/// A 2.7.0 client reads its positions only once that answer arrives. The
/// owning engine's `Open` already counts everything the daemon had received
/// or seen acknowledged by then. An engine reporting less is a different
/// one or lost its place when an old `Welcome` overtook data on another path.
#[cfg(feature = "native")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct LegacyMark {
    recv_next: u64,
    acked_next: u64,
}

/// Whose `Open` a 2.7.0 client sent, as far as its positions can tell.
#[cfg(feature = "native")]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum LegacyOpen {
    /// The positions fit the session: attach without moving it back.
    Owner,
    /// Another engine, such as a reloaded app. It must not join this session.
    Other,
    /// First positions on a session that moved on during the handshake:
    /// either a sibling path's delayed `Open` or a restart.
    Unclear,
}

/// Outcome of attaching a path to a [`ServerSession`].
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) struct AttachResult {
    /// `Control::Welcome` reflecting the authoritative post-attach positions.
    pub welcome: Control,
    /// True when a fresh engine replaced a prior engine instance and detached
    /// every previously attached path.
    pub detached_others: bool,
}

impl ServerSession {
    /// Creates a session with a fresh resume token.
    pub fn new(session_id: SessionId, now_ms: u64) -> Result<Self, SessionError> {
        let mut token = [0u8; TOKEN_LEN];
        getrandom::fill(&mut token).map_err(|_| SessionError::BadTicket)?;
        Ok(Self {
            session_id,
            token,
            device: None,
            layer: SessionLayer::new(),
            active_path: None,
            attached: BTreeSet::new(),
            created_ms: now_ms,
            last_seen_ms: now_ms,
            engine_id: None,
            #[cfg(feature = "native")]
            delivered_frames: 0,
            #[cfg(feature = "native")]
            superseded: false,
            peer_inflates: Arc::default(),
            retransmit: Retransmit::new(INITIAL_RTO_MS),
            standby: BTreeMap::new(),
        })
    }

    /// Creates a session with a known token (tests and persistence).
    pub fn with_token(session_id: SessionId, token: [u8; TOKEN_LEN], now_ms: u64) -> Self {
        Self {
            session_id,
            token,
            device: None,
            layer: SessionLayer::new(),
            active_path: None,
            attached: BTreeSet::new(),
            created_ms: now_ms,
            last_seen_ms: now_ms,
            engine_id: None,
            #[cfg(feature = "native")]
            delivered_frames: 0,
            #[cfg(feature = "native")]
            superseded: false,
            peer_inflates: Arc::default(),
            retransmit: Retransmit::new(INITIAL_RTO_MS),
            standby: BTreeMap::new(),
        }
    }

    /// Notes whether the engine that just attached inflates compressed
    /// frames (ADR-211), from the record that opened its path: the `Open`
    /// itself, or the proof that follows a one-round-trip handshake. Set
    /// under the session lock when a path attaches, so an older engine that
    /// takes the session over (a downgrade restoring a saved ticket) gets no
    /// compressed frame from then on: the daemon's command loop inflates any
    /// queued frame again before it enters the window.
    pub fn note_peer_inflates(&self, inflates: bool) {
        self.peer_inflates.store(inflates, Ordering::Relaxed);
    }

    /// Whether the client inflates compressed frames, as the latest attach
    /// said.
    pub fn inflates(&self) -> bool {
        self.peer_inflates.load(Ordering::Relaxed)
    }

    /// Whether attaching an engine that does not inflate, with this `mode`
    /// and receive position, would send it a compressed frame again: an
    /// unacknowledged compressed record the resume keeps in the window
    /// (ADR-211). Such a resume must be refused, so the client starts a
    /// fresh session instead of reading deflate bytes as JSON. A takeover by
    /// a new engine resets the window and never does.
    pub fn would_replay_compressed(&self, client_recv_next: u64, mode: OpenMode) -> bool {
        match mode {
            OpenMode::Fresh(id) if self.engine_id != Some(id) => false,
            _ => self.layer.has_compressed_from(client_recv_next),
        }
    }

    /// The flag [`Self::note_peer_inflates`] sets, for the application's
    /// sender.
    pub fn peer_inflates(&self) -> Arc<AtomicBool> {
        Arc::clone(&self.peer_inflates)
    }

    /// Records the authenticated device for this session.
    pub fn set_device(&mut self, device: [u8; KEY_LEN]) {
        self.device = Some(device);
    }

    /// Constant-time token check.
    pub fn token_matches(&self, candidate: &[u8; TOKEN_LEN]) -> bool {
        self.token.ct_eq(candidate).into()
    }

    /// Check positions at Open arrival, before promising a Welcome. At proof
    /// time other paths may have advanced legitimately. They share the same
    /// engine and therefore the same windows.
    #[cfg(any(feature = "native", test))]
    pub(crate) fn validate_open(
        &self,
        recv_next: u64,
        send_next: u64,
        mode: OpenMode,
    ) -> Result<bool, RejectReason> {
        match mode {
            // Judged at commit, against the positions before the handshake.
            OpenMode::Legacy => Ok(false),
            OpenMode::Fresh(id) => Ok(self.engine_id != Some(id)),
            OpenMode::Continuing(id) => {
                if self.engine_id != Some(id) {
                    return Err(RejectReason::SessionExpired);
                }
                let end = self.layer.next_seq();
                let start = self.layer.oldest_unacked().unwrap_or(end);
                if !(start..=end).contains(&recv_next) || send_next < self.layer.recv_next() {
                    return Err(RejectReason::PositionMismatch);
                }
                Ok(false)
            }
        }
    }

    /// The session's positions now, taken before answering a handshake.
    #[cfg(feature = "native")]
    pub(crate) fn legacy_mark(&self) -> LegacyMark {
        LegacyMark {
            recv_next: self.layer.recv_next(),
            acked_next: self.acked_next(),
        }
    }

    /// The first outgoing sequence the client has not acknowledged.
    #[cfg(feature = "native")]
    fn acked_next(&self) -> u64 {
        self.layer
            .oldest_unacked()
            .unwrap_or_else(|| self.layer.next_seq())
    }

    /// Decides whose `Open` this is for a 2.7.0 client, which sends no engine
    /// id. `mark` is absent when the positions were not read after an answer
    /// of this daemon, so nothing can be proven from them.
    ///
    /// An engine that has not been welcomed yet always reports (1, 1). While
    /// the daemon has seen neither data nor acknowledgements, a restart
    /// looks like a second path.
    #[cfg(feature = "native")]
    pub(crate) fn judge_legacy_open(
        &self,
        recv_next: u64,
        send_next: u64,
        mark: Option<LegacyMark>,
    ) -> LegacyOpen {
        let (recv_next, send_next) = (recv_next.max(1), send_next.max(1));
        // An identified engine always names itself, so this is not it.
        if self.engine_id.is_some() || recv_next > self.layer.next_seq() {
            return LegacyOpen::Other;
        }
        if mark.is_some_and(|mark| send_next < mark.recv_next || recv_next < mark.acked_next) {
            return LegacyOpen::Other;
        }
        if send_next >= self.layer.recv_next() && recv_next >= self.acked_next() {
            return LegacyOpen::Owner;
        }
        // Behind, but only by what moved during the handshake. Past the first
        // positions the engine was welcomed here, so this is a late sibling.
        if mark.is_some() && (recv_next, send_next) != (1, 1) {
            LegacyOpen::Owner
        } else {
            LegacyOpen::Unclear
        }
    }

    /// Attaches a new path the way a 2.7.0 client asks for it.
    pub fn attach(
        &mut self,
        path: PathId,
        client_recv_next: u64,
        client_send_next: u64,
        now_ms: u64,
    ) -> Result<Control, SessionError> {
        self.attach_with_mode(
            path,
            client_recv_next,
            client_send_next,
            now_ms,
            OpenMode::Legacy,
        )
        .map(|result| result.welcome)
    }

    /// Commit an authenticated Open. A delayed sibling proof can only
    /// acknowledge records, even if it started as Fresh before the winner.
    pub(crate) fn attach_with_mode(
        &mut self,
        path: PathId,
        client_recv_next: u64,
        _client_send_next: u64,
        now_ms: u64,
        mode: OpenMode,
    ) -> Result<AttachResult, SessionError> {
        let mut detached_others = false;
        match mode {
            OpenMode::Fresh(id) if self.engine_id != Some(id) => {
                self.engine_id = Some(id);
                detached_others = !self.attached.is_empty();
                self.attached.clear();
                self.standby.clear();
                self.active_path = None;
                self.layer = SessionLayer::new();
            }
            // Never moves the session back: a delayed Open would deliver
            // requests twice, or reuse sequences the client already has and
            // lose replies. `judge_legacy_open` turned a restart away.
            OpenMode::Legacy => self.layer.apply_peer_position(client_recv_next),
            OpenMode::Fresh(id) | OpenMode::Continuing(id) => {
                if self.engine_id != Some(id) {
                    return Err(SessionError::BadTicket);
                }
                if matches!(mode, OpenMode::Continuing(_)) {
                    self.layer.apply_peer_position(client_recv_next);
                }
            }
        }
        self.attached.insert(path);
        self.select_path(Some(path));
        self.last_seen_ms = now_ms;
        #[cfg(feature = "native")]
        {
            self.superseded = false;
        }
        let (recv_next, send_next) = self.layer.resume_state();
        Ok(AttachResult {
            welcome: Control::Welcome {
                token: self.token,
                recv_next,
                send_next,
            },
            detached_others,
        })
    }

    #[cfg(any(feature = "native", test))]
    pub(crate) fn set_active_relay(&mut self, relay: bool) {
        self.retransmit.relay = relay;
    }

    fn select_path(&mut self, next: Option<PathId>) {
        if self.active_path == next {
            return;
        }
        let previous = self.active_path;
        self.active_path = next;
        let mut next_state = next
            .and_then(|path| self.standby.remove(&path))
            .unwrap_or_else(|| Retransmit::new(INITIAL_RTO_MS));
        // The other path or a resume may have advanced the shared cursor.
        next_state.forget_through(self.layer.peer_ack());
        let mut old = std::mem::replace(&mut self.retransmit, next_state);
        if let Some(path) = previous.filter(|id| self.attached.contains(id)) {
            // A later acknowledgement may refer to the competing path's
            // copy. Keep the estimate, but never finish this sample.
            old.timed = None;
            old.relay_bytes = INITIAL_RELAY_BYTES;
            old.min_rtt_ms = None;
            old.delivery_bytes_per_ms = None;
            old.selective = (0, 0);
            old.missing = None;
            old.probes.clear();
            self.standby.insert(path, old);
        }
    }

    /// Detaches a path, promoting the most recently attached remaining path if
    /// it was active.
    pub fn detach(&mut self, path: PathId) -> Option<PathId> {
        self.attached.remove(&path);
        self.standby.remove(&path);
        if self.active_path == Some(path) {
            self.select_path(self.attached.iter().next_back().copied());
        }
        self.active_path
    }

    /// Records that an authenticated record arrived, even one that carries no
    /// application data.
    ///
    /// The resume grace is measured from this instant. A health probe proves
    /// the device is alive, so a session that was idle on probes alone must
    /// stay resumable after its path detaches.
    pub fn mark_seen(&mut self, now_ms: u64) {
        self.last_seen_ms = now_ms;
    }

    /// Applies one received record and makes `path` the active outbound path
    /// so replies follow the client's live path instead of a stale or half-open
    /// attachment.
    pub fn on_record(
        &mut self,
        path: PathId,
        record: Incoming,
        now_ms: u64,
    ) -> Result<Vec<AppFrame>, SessionError> {
        if !self.attached.contains(&path) {
            return Err(SessionError::BadTicket);
        }
        // Only the daemon compresses (ADR-211): a client never does, so the
        // daemon inflates nothing a client sends.
        if record.compressed && record.kind == IncomingKind::Data {
            return Err(SessionError::Protocol("a client sent a compressed frame"));
        }
        self.mark_seen(now_ms);
        self.select_path(Some(path));
        let advanced = record.ack > self.layer.peer_ack();
        self.retransmit
            .on_ack(record.ack, record.ack_bits, now_ms, advanced);
        self.layer.on_record(record, now_ms)?;
        // Uncompressed frames are bounded by the receive window already, so
        // the daemon hands on everything in order at once. A drain stops at
        // its byte budget, and only taking the deliveries resets it, so take
        // them between drains: otherwise a gap that closes over more than
        // one budget would never stop draining.
        let mut out = self.layer.take_deliveries();
        while self.layer.has_ready() {
            self.layer.drain_ready()?;
            out.append(&mut self.layer.take_deliveries());
        }
        Ok(out)
    }

    /// Queues one outgoing frame.
    pub fn send(&mut self, frame: AppFrame, now_ms: u64) -> Result<(), SessionError> {
        // The command loop may admit several downloads before the path
        // task wakes. Apply the idle limit before it admits another one.
        self.retransmit.age_window(now_ms);
        self.layer.enqueue(frame, now_ms)
    }

    /// Whether a frame of `payload_len` bytes fits the retransmit window now.
    pub fn has_room_for(&self, payload_len: usize) -> bool {
        self.layer.has_room_for(payload_len)
    }

    /// Whether a download frame of `payload_len` bytes may join the
    /// retransmit window now, leaving the rest of it to other traffic.
    #[cfg(feature = "native")]
    pub fn has_room_for_download(&self, payload_len: usize) -> bool {
        if let Some(limit) = self.retransmit.relay_limit() {
            // Live events may keep the queue nonempty indefinitely. Admit
            // one full download fragment behind a modest event backlog.
            // This only queues it in sequence. The wire limit still applies.
            let admission = limit.saturating_add(16 * 1024).max(payload_len);
            return self
                .layer
                .has_room_for_download_with_limit(payload_len, admission);
        }
        self.layer.has_room_for_download(payload_len)
    }

    /// Records to send on the active path now.
    pub fn sendable(&mut self, now_ms: u64, all: bool) -> Vec<Outgoing> {
        self.retransmit.sendable(&mut self.layer, now_ms, all)
    }

    #[cfg(feature = "native")]
    pub(crate) fn send_batch(
        &mut self,
        now_ms: u64,
        all: bool,
    ) -> (Vec<Outgoing>, Option<Control>) {
        self.retransmit
            .send_batch(&mut self.layer, now_ms, all, None)
    }

    /// Control replies must never promote a standby path.
    #[cfg(feature = "native")]
    pub(crate) fn on_pong(
        &mut self,
        path: PathId,
        ack: u64,
        bits: u32,
        probe: (u64, u64),
        now_ms: u64,
    ) {
        if self.active_path == Some(path) {
            self.retransmit
                .on_pong(&mut self.layer, ack, bits, probe, now_ms);
        }
    }

    /// When a retransmit, relay probe or coalesced acknowledgement is due.
    pub fn next_deadline(&self, ack_delay_ms: u64) -> Option<u64> {
        self.retransmit.next_deadline(&self.layer, ack_delay_ms)
    }

    /// Whether a bare acknowledgement is due.
    pub fn take_ack(&mut self, now_ms: u64, delay_ms: u64) -> Option<(u64, u32)> {
        if self.layer.should_ack(now_ms, delay_ms) {
            Some(self.layer.ack_state())
        } else {
            None
        }
    }

    /// Current ack fields to piggyback on an outgoing record.
    pub fn ack_state(&self) -> (u64, u32) {
        self.layer.ack_state()
    }
}

impl std::fmt::Debug for ServerSession {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("ServerSession")
            .field("session_id", &hex::encode(self.session_id))
            .field("active_path", &self.active_path)
            .field("attached", &self.attached)
            .finish_non_exhaustive()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::session::IncomingKind;
    use crate::wire::SESSION_ID_LEN;

    fn daemon_identity() -> DeviceIdentity {
        DeviceIdentity::generate().unwrap()
    }

    #[test]
    fn pairing_policy_allows_known_and_psk_devices_only() {
        let known = [1u8; KEY_LEN];
        let unknown = [2u8; KEY_LEN];
        let policy = PairingPolicy::new([known]).allow_psk_pairing(true);
        assert_eq!(policy.authorize(&known, false), Ok(false));
        assert_eq!(policy.authorize(&unknown, true), Ok(true));
        assert_eq!(
            policy.authorize(&unknown, false),
            Err(RejectReason::NotPaired)
        );
        let mut revoked = policy.clone();
        revoked.revoke(known);
        // Removed, then paired again with a new code: asked for the secret
        // first, and let in only with it.
        assert_eq!(
            revoked.authorize(&known, false),
            Err(RejectReason::NotPaired)
        );
        assert_eq!(revoked.authorize(&known, true), Ok(true));
        revoked.set_psk_pairing(false);
        assert_eq!(revoked.authorize(&known, true), Err(RejectReason::Revoked));
        assert_eq!(revoked.authorize(&known, false), Err(RejectReason::Revoked));
        revoked.unpair(known);
        assert_eq!(
            revoked.authorize(&known, false),
            Err(RejectReason::NotPaired)
        );
        revoked.revoke(known);
        revoked.allow(known);
        assert_eq!(revoked.authorize(&known, false), Ok(false));
        revoked.unpair(known);
        assert_eq!(
            revoked.authorize(&known, false),
            Err(RejectReason::NotPaired)
        );
    }

    #[test]
    fn psk_pairing_completes_and_reports_the_device() {
        let daemon = daemon_identity();
        let client = DeviceIdentity::generate().unwrap();
        let session = [4u8; SESSION_ID_LEN];
        let psk = [9u8; TOKEN_LEN];
        let policy = PairingPolicy::new(Vec::new()).allow_psk_pairing(true);
        let mut path = ServerPath::new(session, daemon.clone(), Some(psk), RekeyLimits::default());

        let (mut initiator, message1) = Handshake::start_initiator(&HandshakeConfig {
            session_id: &session,
            local_static: client.noise_secret(),
            remote_static: Some(&daemon.public().noise_public),
            psk: Some(&psk),
        })
        .unwrap();
        let reply = path.on_handshake(&message1, &policy).unwrap();
        let ServerHandshakeStep::Complete {
            device,
            newly_paired: true,
            reply: Some(message2),
        } = reply
        else {
            panic!("expected a completed pairing with the handshake reply, got {reply:?}");
        };
        assert_eq!(device, client.public().noise_public);
        initiator.read(&message2).unwrap();
        assert!(path.is_ready());
        assert_eq!(path.device().unwrap(), client.public().noise_public);
    }

    #[test]
    fn an_unpaired_device_is_rejected_after_message_one() {
        let daemon = daemon_identity();
        let client = DeviceIdentity::generate().unwrap();
        let session = [5u8; SESSION_ID_LEN];
        let policy = PairingPolicy::new(Vec::new());
        let mut path = ServerPath::new(session, daemon.clone(), None, RekeyLimits::default());
        let (_initiator, message1) = Handshake::start_initiator(&HandshakeConfig {
            session_id: &session,
            local_static: client.noise_secret(),
            remote_static: Some(&daemon.public().noise_public),
            psk: None,
        })
        .unwrap();
        assert_eq!(
            path.on_handshake(&message1, &policy).unwrap(),
            ServerHandshakeStep::Rejected(RejectReason::NotPaired)
        );
    }

    #[test]
    fn resume_preserves_sequence_numbers_across_paths() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.send(AppFrame::text("a"), 0).unwrap();
        session.send(AppFrame::text("b"), 0).unwrap();
        assert_eq!(session.sendable(0, false).len(), 2);
        // Client only received the first record, so its next expected sequence
        // is 2; both directions have sent one record (next sends are 2).
        let reply = session.attach(2, 2, 2, 10).unwrap();
        let Control::Welcome { recv_next, .. } = reply else {
            panic!("expected welcome");
        };
        assert_eq!(recv_next, 1);
        assert_eq!(session.active_path, Some(2));
        // The unacked second record is retransmitted on the new path.
        assert_eq!(session.sendable(10, true).len(), 1);
    }

    fn acknowledge(session: &mut ServerSession, ack: u64, ack_bits: u32, now_ms: u64) {
        let ack = Incoming {
            kind: IncomingKind::Ack,
            binary: false,
            compressed: false,
            msg_id: 0,
            frag_index: 0,
            frag_last: true,
            seq: 0,
            ack,
            ack_bits,
            payload: Vec::new(),
        };
        session.on_record(1, ack, now_ms).unwrap();
    }

    #[test]
    fn a_slow_link_is_not_sent_copies_of_what_is_still_on_its_way() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        session.send(AppFrame::text("a"), 0).unwrap();
        assert_eq!(session.sendable(0, false).len(), 1);
        assert!(session.sendable(900, false).is_empty());
        acknowledge(&mut session, 1, 0, 900);

        // The measured 900 ms round trip sets the pace, then backs off.
        session.send(AppFrame::text("b"), 1_000).unwrap();
        assert_eq!(session.sendable(1_000, false).len(), 1);
        assert!(session.sendable(3_600, false).is_empty());
        assert_eq!(session.sendable(3_700, false).len(), 1);
        assert!(session.sendable(9_000, false).is_empty());
        assert_eq!(session.sendable(9_100, false).len(), 1);

        // Moving to another path does not wait for the old path's timeout.
        session.attach(2, 2, 1, 9_200).unwrap();
        assert_eq!(session.sendable(9_200, true).len(), 1);
        session.detach(2);
        assert!(session.sendable(9_450, false).is_empty());
        assert_eq!(session.retransmit.rtt, Some((900, 450)));
        assert!(session.retransmit.timed.is_none());
    }

    #[test]
    fn a_relay_bounds_replies_and_replay_and_wakes_only_for_the_visible_window() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        session.set_active_relay(true);
        for _ in 0..300 {
            session.send(AppFrame::text("event"), 0).unwrap();
        }
        assert_eq!(session.sendable(0, false).len(), 128);
        assert_eq!(session.next_deadline(40), Some(INITIAL_RTO_MS));
        assert!(session.sendable(INITIAL_RTO_MS, false).is_empty());
        acknowledge(&mut session, 100, 0, 1_100);
        let next = session.sendable(1_100, false);
        assert_eq!(next.len(), 100);
        assert_eq!(next[0].seq, 129);
        session.attach(2, 101, 1, 1_200).unwrap();
        session.set_active_relay(true);
        assert_eq!(session.sendable(1_200, true).len(), 128);
        assert!(session.retransmit.timed.is_none());
        session.detach(2);
        assert!(session.sendable(1_450, false).is_empty());
    }

    #[cfg(feature = "native")]
    #[test]
    fn continuous_events_cannot_starve_a_full_download_fragment() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        session.set_active_relay(true);
        let event = AppFrame::text("e".repeat(256));
        // A new event every 500 ms, each ack 900 ms later. The queue
        // never empties, even on a healthy link.
        for at in [0, 500] {
            session.send(event.clone(), at).unwrap();
            assert_eq!(session.sendable(at, false).len(), 1);
        }
        let size = crate::MAX_FRAGMENT_BYTES;
        assert!(session.has_room_for_download(size));
        session.send(AppFrame::binary(vec![0; size]), 500).unwrap();
        assert!(!session.has_room_for_download(size));
        assert!(session.sendable(500, false).is_empty());
        acknowledge(&mut session, 1, 0, 900);
        session.send(event.clone(), 1_000).unwrap();
        assert!(session.sendable(1_000, false).is_empty());
        acknowledge(&mut session, 2, 0, 1_400);
        let flight = session.sendable(1_400, false);
        assert_eq!(flight.len(), 1);
        assert_eq!(flight[0].seq, 3);
        assert_eq!(flight[0].payload.len(), size);
        session.send(event, 1_500).unwrap();
        acknowledge(&mut session, 3, 0, 2_300);
        assert_eq!(session.sendable(2_300, false).len(), 2);
    }

    #[cfg(feature = "native")]
    #[test]
    fn only_prompt_bulk_delivery_opens_more_room_for_downloads() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        session.set_active_relay(true);
        let size = crate::MAX_FRAGMENT_BYTES;
        assert!(session.has_room_for_download(size));
        session.send(AppFrame::binary(vec![0; size]), 0).unwrap();
        assert!(!session.has_room_for_download(size));
        assert_eq!(session.send_batch(0, false).0.len(), 1);
        session.on_pong(1, 1, 0, (1, 0), 700);
        for _ in 0..2 {
            assert!(session.has_room_for_download(size));
            session.send(AppFrame::binary(vec![0; size]), 700).unwrap();
        }
        assert_eq!(session.send_batch(700, false).0.len(), 2);
        acknowledge(&mut session, 3, 0, 2_500);
        assert_eq!(session.retransmit.relay_bytes, INITIAL_RELAY_BYTES);
    }

    #[test]
    fn mixed_replies_allow_for_the_transfer_time_and_keep_capacity_across_a_pause() {
        for (base, bytes_per_ms, expected) in [(190, 125, 2), (600, 250, 4), (600, 1_250, 8)] {
            let mut timing = Retransmit::new(INITIAL_RTO_MS);
            timing.relay = true;
            for _ in 0..8 {
                timing.observe_delivery(base, 100);
                let bytes = timing.relay_bytes;
                let transfer = (bytes as u64).div_ceil(bytes_per_ms);
                timing.observe_delivery(base + transfer, bytes);
            }
            assert_eq!(timing.relay_bytes, expected * INITIAL_RELAY_BYTES);
            timing.age_window(10_000);
            assert_eq!(timing.relay_bytes, expected * INITIAL_RELAY_BYTES);
            timing.age_window(30_000);
            assert_eq!(timing.relay_bytes, 2 * INITIAL_RELAY_BYTES);
            timing.age_window(60_000);
            assert_eq!(timing.relay_bytes, INITIAL_RELAY_BYTES);
        }
    }

    #[test]
    fn a_relay_bounds_large_replies_and_a_direct_path_can_take_the_whole_backlog() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        session.set_active_relay(true);
        for _ in 0..2 {
            session
                .send(AppFrame::binary(vec![0; 512 * 1024]), 0)
                .unwrap();
        }
        let flight = session.sendable(0, true);
        assert_eq!(flight.len(), 1);
        assert_eq!(flight[0].payload.len(), crate::MAX_FRAGMENT_BYTES);
        assert!(session.sendable(1, false).is_empty());
        session.attach(2, 1, 1, 2).unwrap();
        let direct = session.sendable(2, true);
        assert_eq!(
            direct.iter().map(|r| r.payload.len()).sum::<usize>(),
            1024 * 1024
        );
    }

    #[cfg(feature = "native")]
    #[test]
    fn a_slow_relay_learns_from_the_first_reply_without_replaying_it() {
        for latency in [1_500, 2_000] {
            let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
            session.attach(1, 1, 1, 0).unwrap();
            session.set_active_relay(true);
            for seq in 1..=5 {
                let now = (seq - 1) * 3_000;
                session.send(AppFrame::text("reply"), now).unwrap();
                assert_eq!(session.send_batch(now, false).0.len(), 1);
                let (data, probe) = session.send_batch(now + INITIAL_RTO_MS, false);
                assert!(data.is_empty());
                assert_eq!(probe.is_some(), seq == 1);
                acknowledge(&mut session, seq, 0, now + latency);
                assert_eq!(session.retransmit.rtt.unwrap().0, latency);
                assert_eq!(session.next_deadline(40), None);
            }
            assert_eq!(session.layer.retransmits(), 0);
        }
    }

    #[cfg(feature = "native")]
    #[test]
    fn lost_probes_back_off_and_a_late_echo_can_still_acknowledge_data() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        session.set_active_relay(true);
        session.send(AppFrame::text("reply"), 0).unwrap();
        session.send_batch(0, false);
        for now in [1_000, 3_000, 7_000] {
            assert_eq!(session.next_deadline(40), Some(now));
            let (data, probe) = session.send_batch(now, false);
            assert!(data.is_empty());
            assert!(matches!(probe, Some(Control::Ping { nonce: 1, sent_ms }) if sent_ms == now));
        }
        session.on_pong(1, 1, 0, (1, 2_999), 7_100);
        assert_eq!(session.layer.peer_ack(), 0);
        session.on_pong(1, 1, 0, (1, 3_000), 7_200);
        assert_eq!(session.retransmit.rtt, Some((4_200, 2_100)));
        assert_eq!(session.next_deadline(40), None);
        assert_eq!(session.layer.retransmits(), 0);
    }

    #[cfg(feature = "native")]
    #[test]
    fn a_slow_download_does_not_retry_each_fragment_while_it_drains() {
        for bytes_per_ms in [8, 16] {
            let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
            session.attach(1, 1, 1, 0).unwrap();
            session.set_active_relay(true);
            session
                .send(AppFrame::binary(vec![0; 512 * 1024]), 0)
                .unwrap();
            let mut now = 0;
            let mut flight = VecDeque::from(session.send_batch(now, false).0);
            let mut delivered = 0;
            while let Some(record) = flight.pop_front() {
                let arrives = now + (record.payload.len() as u64).div_ceil(bytes_per_ms) + 200;
                while let Some(at) = session.next_deadline(40).filter(|at| *at < arrives) {
                    let (data, probe) = session.send_batch(at, false);
                    assert!(data.is_empty());
                    assert!(probe.is_some());
                    assert!(session.next_deadline(40).unwrap() > at);
                }
                now = arrives;
                delivered += record.payload.len();
                acknowledge(&mut session, record.seq, 0, now);
                flight.extend(session.send_batch(now, false).0);
            }
            assert_eq!(delivered, 512 * 1024);
            assert_eq!(session.layer.retransmits(), 0);
        }
    }

    #[cfg(feature = "native")]
    #[test]
    fn a_probe_overtaking_a_missing_bulk_record_allows_an_early_repair() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        session.set_active_relay(true);
        session
            .send(AppFrame::binary(vec![0; 60 * 1024]), 0)
            .unwrap();
        let (_, probe) = session.send_batch(0, false);
        let Some(Control::Ping { nonce, sent_ms }) = probe else {
            panic!("missing probe");
        };
        assert!(session.sendable(1_000, false).is_empty());
        session.on_pong(1, 0, 0, (nonce, sent_ms), 1_001);
        assert_eq!(session.sendable(1_001, false).len(), 1);
        session.on_pong(1, 0, 0, (nonce, sent_ms), 1_002);
        assert!(session.sendable(3_002, false).is_empty());
    }

    #[cfg(feature = "native")]
    #[test]
    fn a_bulk_replay_requests_progress_only_from_the_active_relay() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        session.set_active_relay(true);
        session
            .send(AppFrame::binary(vec![0; 60 * 1024]), 0)
            .unwrap();
        session.attach(2, 1, 1, 10).unwrap();
        session.set_active_relay(true);
        let (records, probe) = session.send_batch(10, true);
        let ack = records.last().unwrap().seq;
        assert!(matches!(probe, Some(Control::Ping { .. })));
        session.on_pong(1, ack, 0, (ack, 10), 20);
        assert_eq!(session.active_path, Some(2));
        assert_eq!(session.next_deadline(40), Some(2_010));
        session.on_pong(2, ack, 0, (ack, 10), 30);
        assert_eq!(session.next_deadline(40), None);
    }

    #[test]
    fn a_replay_does_not_postpone_the_original_paths_retry() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        session.send(AppFrame::text("pending"), 0).unwrap();
        assert_eq!(session.sendable(0, false).len(), 1);
        session.attach(2, 1, 1, 900).unwrap();
        assert_eq!(session.sendable(900, true).len(), 1);
        assert_eq!(session.next_deadline(40), Some(1_900));
        session.detach(2);
        assert_eq!(session.next_deadline(40), Some(1_000));
        assert!(session.sendable(950, false).is_empty());
        assert_eq!(session.sendable(1_000, false).len(), 1);
    }

    #[test]
    fn a_returning_path_sends_only_what_it_missed() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        session.send(AppFrame::text("a"), 0).unwrap();
        session.sendable(0, false);
        session.attach(2, 1, 1, 10).unwrap();
        session.send(AppFrame::text("b"), 10).unwrap();
        session.sendable(10, true);
        acknowledge(&mut session, 0, 0, 50);
        let recovered = session.sendable(50, false);
        assert_eq!(recovered.len(), 1);
        assert_eq!(recovered[0].seq, 2);
        assert!(session.retransmit.timed.is_none());
    }

    #[cfg(feature = "native")]
    #[test]
    fn a_missing_relay_tail_repairs_one_confirmed_gap_per_pong() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        session.set_active_relay(true);
        for _ in 0..8 {
            session.send(AppFrame::text("event"), 0).unwrap();
        }
        assert_eq!(session.send_batch(0, false).0.len(), 8);
        let mut now = INITIAL_RTO_MS;
        let (data, mut probe) = session.send_batch(now, false);
        assert!(data.is_empty());
        for seq in 1..=8 {
            let Some(Control::Ping { nonce, sent_ms }) = probe else {
                panic!("missing probe");
            };
            now += 200;
            session.on_pong(1, seq - 1, 0, (nonce, sent_ms), now);
            let (repair, next) = session.send_batch(now, false);
            assert_eq!(repair.len(), 1);
            assert_eq!(repair[0].seq, seq);
            assert!(session.retransmit.timed.is_none());
            assert_eq!(session.retransmit.rtt.unwrap().0, 200);
            probe = next;
        }
        acknowledge(&mut session, 8, 0, now + 200);
        assert_eq!(session.next_deadline(40), None);
    }

    #[test]
    fn a_window_draining_in_order_waits_for_progress_to_stop() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        for text in ["a", "b", "c"] {
            session.send(AppFrame::text(text), 0).unwrap();
        }
        assert_eq!(session.sendable(0, false).len(), 3);
        acknowledge(&mut session, 1, 0, 900);
        assert!(session.sendable(1_000, false).is_empty());
        acknowledge(&mut session, 2, 0, 1_800);
        session.send(AppFrame::text("d"), 1_900).unwrap();
        let fresh = session.sendable(1_900, false);
        assert_eq!(fresh.len(), 1);
        assert_eq!(fresh[0].seq, 4);
        // Duplicate acknowledgements do not defer recovery indefinitely.
        acknowledge(&mut session, 2, 0, 2_700);
        assert_eq!(session.next_deadline(40), Some(2_800));
        let retry = session.sendable(2_800, false);
        assert_eq!(retry.len(), 1);
        assert_eq!(retry[0].seq, 3);
    }

    #[test]
    fn only_the_missing_session_record_is_sent_again() {
        let mut session = ServerSession::with_token([6u8; SESSION_ID_LEN], [7u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        for text in ["a", "b", "c"] {
            session.send(AppFrame::text(text), 0).unwrap();
        }
        assert_eq!(session.sendable(0, false).len(), 3);
        // Record 1 is missing; 2 and 3 arrived.
        acknowledge(&mut session, 0, 0b11, 100);
        let again = session.sendable(1_000, false);
        assert_eq!(
            again.iter().map(|record| record.seq).collect::<Vec<_>>(),
            [1]
        );
    }

    #[test]
    fn token_comparison_rejects_a_wrong_token() {
        let session = ServerSession::with_token([8u8; SESSION_ID_LEN], [1u8; TOKEN_LEN], 0);
        assert!(session.token_matches(&[1u8; TOKEN_LEN]));
        assert!(!session.token_matches(&[2u8; TOKEN_LEN]));
    }

    #[test]
    fn detaching_the_active_path_promotes_another() {
        let mut session = ServerSession::with_token([9u8; SESSION_ID_LEN], [1u8; TOKEN_LEN], 0);
        let _ = session.attach(1, 1, 1, 0).unwrap();
        let _ = session.attach(2, 1, 1, 0).unwrap();
        assert_eq!(session.active_path, Some(2));
        assert_eq!(session.detach(2), Some(1));
    }

    #[test]
    fn delivery_of_a_data_record() {
        let mut session = ServerSession::with_token([3u8; SESSION_ID_LEN], [1u8; TOKEN_LEN], 0);
        let record = Incoming {
            kind: IncomingKind::Data,
            binary: false,
            compressed: false,
            msg_id: 1,
            frag_index: 0,
            frag_last: true,
            seq: 1,
            ack: 0,
            ack_bits: 0,
            payload: b"hello".to_vec(),
        };
        session.attach(1, 1, 1, 0).unwrap();
        let frames = session.on_record(1, record, 0).unwrap();
        assert_eq!(frames, vec![AppFrame::text("hello")]);
    }

    #[test]
    fn a_gap_closing_over_more_than_one_drain_budget_delivers_everything_in_order() {
        use crate::session::MAX_DRAIN_BYTES;
        // Plain frames well past one drain budget wait behind a missing
        // first record; the daemon must hand them all on when it arrives
        // rather than spin on a drain that stopped at its budget.
        let len = 48 * 1024;
        let frames = (MAX_DRAIN_BYTES / len + 20) as u64;
        assert!(frames as usize * len > MAX_DRAIN_BYTES + crate::DEFAULT_MAX_FRAME_BYTES);
        let record = move |seq: u64| {
            let mut payload = format!("{seq:06}").into_bytes();
            payload.resize(len, b'x');
            Incoming {
                kind: IncomingKind::Data,
                binary: true,
                compressed: false,
                msg_id: seq,
                frag_index: 0,
                frag_last: true,
                seq,
                ack: 0,
                ack_bits: 0,
                payload,
            }
        };
        let mut session = ServerSession::with_token([3u8; SESSION_ID_LEN], [1u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        for seq in 2..=frames {
            assert!(session.on_record(1, record(seq), 0).unwrap().is_empty());
        }
        // On a thread with a deadline, so a spin fails the test instead of
        // hanging the run.
        let (done, result) = std::sync::mpsc::channel();
        std::thread::spawn(move || {
            let _ = done.send(session.on_record(1, record(1), 0));
        });
        let delivered = result
            .recv_timeout(std::time::Duration::from_secs(20))
            .expect("on_record returned")
            .unwrap();
        assert_eq!(delivered.len() as u64, frames);
        for (index, frame) in delivered.iter().enumerate() {
            assert!(frame.binary);
            assert_eq!(frame.payload.len(), len);
            assert_eq!(&frame.payload[..6], format!("{:06}", index + 1).as_bytes());
        }
    }

    #[test]
    fn a_compressed_frame_from_a_client_is_refused() {
        // Only the daemon compresses (ADR-211): it inflates nothing a client
        // sends.
        let mut session = ServerSession::with_token([4u8; SESSION_ID_LEN], [1u8; TOKEN_LEN], 0);
        session.attach(1, 1, 1, 0).unwrap();
        let record = Incoming {
            kind: IncomingKind::Data,
            binary: false,
            compressed: true,
            msg_id: 1,
            frag_index: 0,
            frag_last: true,
            seq: 1,
            ack: 0,
            ack_bits: 0,
            payload: miniz_oxide::deflate::compress_to_vec(b"hello", 1),
        };
        assert_eq!(
            session.on_record(1, record, 0),
            Err(SessionError::Protocol("a client sent a compressed frame"))
        );
    }

    #[test]
    fn only_a_resume_that_keeps_a_compressed_record_would_replay_one() {
        let mut session = ServerSession::with_token([5u8; SESSION_ID_LEN], [1u8; TOKEN_LEN], 0);
        let engine = 0xBB01u64;
        session
            .attach_with_mode(1, 1, 1, 0, OpenMode::Fresh(engine))
            .unwrap();
        session.send(AppFrame::text("plain"), 0).unwrap();
        session
            .send(
                AppFrame {
                    binary: false,
                    compressed: true,
                    payload: vec![7; 16],
                },
                0,
            )
            .unwrap();
        // A two-round-trip resume from the first position keeps seq 2.
        assert!(session.would_replay_compressed(1, OpenMode::Legacy));
        assert!(session.would_replay_compressed(2, OpenMode::Continuing(engine)));
        // Past it, nothing compressed is sent again.
        assert!(!session.would_replay_compressed(3, OpenMode::Legacy));
        // A takeover by another engine resets the window.
        assert!(!session.would_replay_compressed(1, OpenMode::Fresh(0xBB02)));
        assert!(session.would_replay_compressed(1, OpenMode::Fresh(engine)));
    }

    #[test]
    fn attaching_a_second_path_with_stale_positions_never_rewinds_or_duplicates() {
        let mut session = ServerSession::with_token([10u8; SESSION_ID_LEN], [2u8; TOKEN_LEN], 0);
        let engine_a = 0xAA01u64;
        let _ = session
            .attach_with_mode(1, 1, 1, 0, OpenMode::Fresh(engine_a))
            .unwrap();

        // Path 1 delivers write-1 (seq 1), sends reply-1 (seq 1), gets reply-1
        // acked, and queues unacked event-2 (seq 2).
        let req1 = Incoming {
            kind: IncomingKind::Data,
            binary: false,
            compressed: false,
            msg_id: 1,
            frag_index: 0,
            frag_last: true,
            seq: 1,
            ack: 0,
            ack_bits: 0,
            payload: b"write-1".to_vec(),
        };
        assert_eq!(
            session.on_record(1, req1.clone(), 10).unwrap(),
            vec![AppFrame::text("write-1")]
        );
        session.send(AppFrame::text("reply-1"), 15).unwrap();
        let _ = session.sendable(15, false);
        let ack_reply1 = Incoming {
            kind: IncomingKind::Ack,
            binary: false,
            compressed: false,
            msg_id: 0,
            frag_index: 0,
            frag_last: true,
            seq: 0,
            ack: 1,
            ack_bits: 0,
            payload: Vec::new(),
        };
        let _ = session.on_record(1, ack_reply1, 20).unwrap();
        session.send(AppFrame::text("event-2"), 25).unwrap();
        assert_eq!(session.layer.resume_state(), (2, 3));
        assert_eq!(session.layer.oldest_unacked(), Some(2));

        // Path 2 from the same continuing engine finishes a delayed resume with
        // stale (1, 1): must NOT rewind incoming seqs or drop unacked event-2.
        let _ = session
            .attach_with_mode(2, 1, 1, 30, OpenMode::Continuing(engine_a))
            .unwrap();
        assert_eq!(session.layer.resume_state(), (2, 3));
        assert_eq!(session.layer.oldest_unacked(), Some(2));

        // A stale Open arriving only now is refused. A current Open
        // may still replay the retained record without rewinding.
        for (recv_next, send_next) in [(1, 2), (2, 1), (4, 2)] {
            assert_eq!(
                session.validate_open(recv_next, send_next, OpenMode::Continuing(engine_a)),
                Err(RejectReason::PositionMismatch)
            );
        }
        assert_eq!(
            session.validate_open(2, 2, OpenMode::Continuing(engine_a)),
            Ok(false)
        );
        session.detach(1);
        session.detach(2);
        let _ = session
            .attach_with_mode(3, 2, 2, 35, OpenMode::Continuing(engine_a))
            .unwrap();
        assert_eq!(session.layer.resume_state(), (2, 3));
        assert_eq!(session.layer.oldest_unacked(), Some(2));

        // A delayed retransmission of write-1 (seq 1) must be dropped as a
        // duplicate, never delivered twice.
        assert_eq!(
            session.on_record(3, req1, 40).unwrap(),
            Vec::<AppFrame>::new()
        );
        // write-2 (seq 2) delivers immediately in order.
        let req2 = Incoming {
            kind: IncomingKind::Data,
            binary: false,
            compressed: false,
            msg_id: 2,
            frag_index: 0,
            frag_last: true,
            seq: 2,
            ack: 1,
            ack_bits: 0,
            payload: b"write-2".to_vec(),
        };
        assert_eq!(
            session.on_record(3, req2.clone(), 45).unwrap(),
            vec![AppFrame::text("write-2")]
        );

        // A genuinely fresh restarted engine (engine_b != engine_a) resets
        // positions and detaches path 3 even while path 3 is still attached.
        let engine_b = 0xBB02u64;
        let restart = session
            .attach_with_mode(4, 1, 1, 50, OpenMode::Fresh(engine_b))
            .unwrap();
        assert!(restart.detached_others);
        assert!(session.on_record(3, req2, 51).is_err());
        assert_eq!(
            session.attached.iter().copied().collect::<Vec<_>>(),
            vec![4]
        );
        assert_eq!(session.layer.resume_state(), (1, 1));
        assert_eq!(session.layer.oldest_unacked(), None);

        // Superseded engine_a is refused if it tries to continue after engine_b.
        assert!(
            session
                .attach_with_mode(5, 1, 1, 55, OpenMode::Continuing(engine_a))
                .is_err()
        );
    }
}
