//! The path-agnostic reliable session layer (ADR-009).
//!
//! Application frames are fragmented, assigned a per-direction sequence number
//! and kept in a bounded retransmit buffer until the peer acknowledges them.
//! Because this layer is above the path, switching from a dying LAN socket to a
//! warm relay path resumes the same sequence space: the receiver drops
//! duplicates by sequence and fills gaps from the retransmit buffer, so a
//! switch neither loses nor duplicates a frame.
//!
//! Acknowledgements are cumulative plus a 64-bit bitmap for out-of-order
//! sequences. A peer that receives a gap keeps the later records until the gap
//! is retransmitted, which is what makes a mid-stream path switch cheap.
//!
//! Replay protection has two layers: Noise rejects a replayed ciphertext on a
//! path, and [`SessionLayer`] rejects any sequence at or below `recv_next`.
//! A fresh Noise handshake on a new path therefore cannot resurrect old frames.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use serde::{Deserialize, Serialize};

use crate::wire::{SESSION_ID_LEN, SessionId, TOKEN_LEN};
use crate::{DEFAULT_MAX_FRAME_BYTES, MAX_FRAGMENT_BYTES};

/// Default number of unacknowledged records kept for retransmission.
pub const DEFAULT_WINDOW_RECORDS: usize = 1024;

/// Default byte budget of the retransmit buffer.
pub const DEFAULT_WINDOW_BYTES: usize = 16 * 1024 * 1024;

/// Default byte budget for a peer's out-of-order queue.
pub const DEFAULT_RECV_WINDOW_BYTES: usize = 16 * 1024 * 1024;

/// Default byte budget for partially reassembled frames.
pub const DEFAULT_REASSEMBLY_BYTES: usize = 16 * 1024 * 1024;

/// How many decoded bytes one drain of the receive queue hands the
/// application before it stops (ADR-211).
///
/// The receive budgets count bytes as they arrived, so a run of compressed
/// frames held behind a gap could inflate to many times the window when the
/// gap closes. A drain stops once it has delivered this much and leaves the
/// rest queued (still counted against the receive window) for the next drain;
/// one drain therefore delivers at most this plus one frame
/// ([`DEFAULT_MAX_FRAME_BYTES`]). The engine asks for a tick at once while
/// anything is left ([`SessionLayer::has_ready`]).
pub const MAX_DRAIN_BYTES: usize = 4 * 1024 * 1024;

/// One application frame carried end to end.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AppFrame {
    /// True for a binary protocol frame, false for JSON text.
    pub binary: bool,
    /// The payload is raw-deflate compressed (ADR-211). Only a sender sets
    /// it ([`crate::compress::deflate_frame`]); the receiving session layer
    /// inflates the frame, so a delivered frame never has it.
    pub compressed: bool,
    /// Frame bytes.
    pub payload: Vec<u8>,
}

impl AppFrame {
    /// A JSON text frame.
    pub fn text(payload: impl Into<String>) -> Self {
        Self {
            binary: false,
            compressed: false,
            payload: payload.into().into_bytes(),
        }
    }

    /// A binary protocol frame.
    pub fn binary(payload: impl Into<Vec<u8>>) -> Self {
        Self {
            binary: true,
            compressed: false,
            payload: payload.into(),
        }
    }

    /// Returns the payload as UTF-8 when it is a text frame.
    pub fn as_text(&self) -> Option<&str> {
        if self.binary || self.compressed {
            None
        } else {
            std::str::from_utf8(&self.payload).ok()
        }
    }
}

/// Token that lets a client resume a session over a new path.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ResumeTicket {
    /// Logical session id.
    pub session_id: SessionId,
    /// Opaque 256-bit token issued by the daemon.
    pub token: [u8; TOKEN_LEN],
}

impl ResumeTicket {
    /// Serialises the ticket for persistence.
    pub fn encode(&self) -> String {
        format!(
            "{}:{}:{}",
            rein_protocol::legacy::LEGACY_RESUME_PREFIX,
            hex::encode(self.session_id),
            hex::encode(self.token)
        )
    }

    /// Parses [`Self::encode`] output.
    pub fn decode(value: &str) -> Result<Self, SessionError> {
        let mut parts = value.trim().split(':');
        if parts.next() != Some(rein_protocol::legacy::LEGACY_RESUME_PREFIX) {
            return Err(SessionError::BadTicket);
        }
        let session = parts.next().ok_or(SessionError::BadTicket)?;
        let token = parts.next().ok_or(SessionError::BadTicket)?;
        if parts.next().is_some() {
            return Err(SessionError::BadTicket);
        }
        let session = hex::decode(session).map_err(|_| SessionError::BadTicket)?;
        let token = hex::decode(token).map_err(|_| SessionError::BadTicket)?;
        if session.len() != SESSION_ID_LEN || token.len() != TOKEN_LEN {
            return Err(SessionError::BadTicket);
        }
        let mut session_id = [0u8; SESSION_ID_LEN];
        session_id.copy_from_slice(&session);
        let mut token_bytes = [0u8; TOKEN_LEN];
        token_bytes.copy_from_slice(&token);
        Ok(Self {
            session_id,
            token: token_bytes,
        })
    }
}

/// One record queued for transmission.
#[derive(Clone, Debug)]
pub struct Outgoing {
    /// Per-direction sequence.
    pub seq: u64,
    /// Message id shared by the fragments of one application frame.
    pub msg_id: u64,
    /// Zero-based fragment index.
    pub frag_index: u16,
    /// True on the final fragment.
    pub frag_last: bool,
    /// Whether the frame is binary.
    pub binary: bool,
    /// Whether the frame is deflate-compressed (ADR-211).
    pub compressed: bool,
    /// Fragment payload.
    pub payload: Arc<[u8]>,
}

#[derive(Debug)]
struct SendSlot {
    record: Outgoing,
    last_sent_ms: u64,
    sent: bool,
    attempts: u32,
}

#[derive(Debug)]
struct Reassembly {
    binary: bool,
    compressed: bool,
    buffer: Vec<u8>,
    expected: u16,
    done: bool,
}

/// Bounded, reliable, ordered frame delivery above a path.
#[derive(Debug)]
pub struct SessionLayer {
    next_seq: u64,
    next_msg_id: u64,
    send: VecDeque<SendSlot>,
    send_bytes: usize,
    /// Last record carried over to a browser relay from the previous path.
    replay_through: Option<u64>,
    max_window_records: usize,
    max_window_bytes: usize,
    recv_next: u64,
    recv_out_of_order: BTreeMap<u64, Pending>,
    recv_bytes: usize,
    max_recv_bytes: usize,
    reassembly: BTreeMap<u64, Reassembly>,
    reassembly_bytes: usize,
    max_reassembly_bytes: usize,
    peer_ack: u64,
    last_ack_at_ms: u64,
    ack_due: bool,
    deliveries: Vec<AppFrame>,
    /// Decoded bytes in `deliveries`, bounded by [`MAX_DRAIN_BYTES`] per
    /// drain.
    delivered_bytes: usize,
    retransmits: u64,
}

#[derive(Debug)]
struct Pending {
    binary: bool,
    compressed: bool,
    msg_id: u64,
    frag_index: u16,
    frag_last: bool,
    payload: Vec<u8>,
}

impl Default for SessionLayer {
    fn default() -> Self {
        Self::new()
    }
}

impl SessionLayer {
    /// Creates an empty session starting at sequence 1.
    pub fn new() -> Self {
        Self {
            next_seq: 1,
            next_msg_id: 1,
            send: VecDeque::new(),
            send_bytes: 0,
            replay_through: None,
            max_window_records: DEFAULT_WINDOW_RECORDS,
            max_window_bytes: DEFAULT_WINDOW_BYTES,
            recv_next: 1,
            recv_out_of_order: BTreeMap::new(),
            recv_bytes: 0,
            max_recv_bytes: DEFAULT_RECV_WINDOW_BYTES,
            reassembly: BTreeMap::new(),
            reassembly_bytes: 0,
            max_reassembly_bytes: DEFAULT_REASSEMBLY_BYTES,
            peer_ack: 0,
            last_ack_at_ms: 0,
            ack_due: false,
            deliveries: Vec::new(),
            delivered_bytes: 0,
            retransmits: 0,
        }
    }

    /// Adjusts the retransmit window, for tests and constrained devices.
    pub fn with_window(mut self, records: usize, bytes: usize) -> Self {
        self.max_window_records = records.max(1);
        self.max_window_bytes = bytes.max(1);
        self
    }

    /// Next sequence number this side will send, and the next it expects.
    pub fn resume_state(&self) -> (u64, u64) {
        (self.recv_next, self.next_seq)
    }

    /// Restores sequence counters after a resume handshake.
    ///
    /// `recv_next` is the next sequence the peer will send; `next_seq` is the
    /// next sequence this side will send.
    pub fn set_resume_state(&mut self, recv_next: u64, next_seq: u64) {
        self.recv_next = recv_next.max(1);
        self.next_seq = next_seq.max(1);
    }

    /// Applies a peer acknowledgement immediately.
    ///
    /// A resume handshake reports the peer's actual receive position, so records
    /// below it are provably delivered and can leave the retransmit buffer.
    pub fn apply_peer_position(&mut self, recv_next: u64) {
        self.apply_peer_ack(recv_next.saturating_sub(1));
    }

    /// Discards buffered outgoing records and restarts the send sequence.
    ///
    /// Used only when a resume handshake proves the peer never saw sequences
    /// below its reported position (for example after a client restart).
    pub fn reset_outgoing(&mut self, next_seq: u64) {
        self.send.clear();
        self.replay_through = None;
        self.send_bytes = 0;
        self.next_seq = next_seq.max(1);
    }

    /// Moves the receive expectation forward when a resume proves a gap is
    /// unrecoverable. Returns the number of sequences skipped.
    pub fn rebase_incoming(&mut self, next: u64) -> u64 {
        let next = next.max(1);
        if next <= self.recv_next {
            return 0;
        }
        let skipped = next - self.recv_next;
        self.recv_next = next;
        self.recv_out_of_order.clear();
        self.recv_bytes = 0;
        self.reassembly.clear();
        self.reassembly_bytes = 0;
        skipped
    }

    /// Sets the receive expectation exactly, discarding buffered state.
    ///
    /// Used when a resuming peer proves it lost track of earlier sequences
    /// (for example a client process restart). The application protocol's own
    /// resume handles any frames skipped this way.
    pub fn reset_incoming(&mut self, next: u64) {
        self.recv_next = next.max(1);
        self.recv_out_of_order.clear();
        self.recv_bytes = 0;
        self.reassembly.clear();
        self.reassembly_bytes = 0;
        self.ack_due = false;
    }

    /// Highest contiguous sequence received by this side.
    pub fn peer_ack(&self) -> u64 {
        self.peer_ack
    }

    /// Next sequence this side will send.
    pub fn next_seq(&self) -> u64 {
        self.next_seq
    }

    /// Next sequence this side expects to receive.
    pub fn recv_next(&self) -> u64 {
        self.recv_next
    }

    /// Lowest sequence still waiting for an acknowledgement.
    pub fn oldest_unacked(&self) -> Option<u64> {
        self.send.front().map(|slot| slot.record.seq)
    }

    /// Number of records retransmitted so far, for diagnostics and tests.
    pub fn retransmits(&self) -> u64 {
        self.retransmits
    }

    /// Number of unacknowledged records.
    pub fn unacked_records(&self) -> usize {
        self.send.len()
    }

    /// Whether a frame of `payload_len` bytes fits the retransmit window now.
    pub fn has_room_for(&self, payload_len: usize) -> bool {
        let fragments = payload_len.div_ceil(MAX_FRAGMENT_BYTES).max(1);
        self.send.len() + fragments <= self.max_window_records
            && self.send_bytes + payload_len <= self.max_window_bytes
    }

    /// Queues one application frame, fragmenting it when necessary.
    pub fn enqueue(&mut self, frame: AppFrame, _now_ms: u64) -> Result<(), SessionError> {
        if frame.payload.len() > DEFAULT_MAX_FRAME_BYTES {
            return Err(SessionError::FrameTooLarge {
                got: frame.payload.len(),
                max: DEFAULT_MAX_FRAME_BYTES,
            });
        }
        let fragments = frame.payload.len().div_ceil(MAX_FRAGMENT_BYTES).max(1);
        let already = self.send.len();
        if already + fragments > self.max_window_records
            || self.send_bytes + frame.payload.len() > self.max_window_bytes
        {
            return Err(SessionError::Backpressure);
        }
        let msg_id = self.next_msg_id;
        self.next_msg_id += 1;
        for index in 0..fragments {
            let start = index * MAX_FRAGMENT_BYTES;
            let end = ((index + 1) * MAX_FRAGMENT_BYTES).min(frame.payload.len());
            let payload = frame.payload[start..end].to_vec();
            self.send_bytes += payload.len();
            self.send.push_back(SendSlot {
                record: Outgoing {
                    seq: self.next_seq,
                    msg_id,
                    frag_index: index as u16,
                    frag_last: index + 1 == fragments,
                    binary: frame.binary,
                    compressed: frame.compressed,
                    payload: payload.into(),
                },
                last_sent_ms: 0,
                sent: false,
                attempts: 0,
            });
            self.next_seq += 1;
        }
        Ok(())
    }

    /// On a browser handoff the attachment scheduler cannot take back
    /// frames already in the session. Replay one small flight at a time.
    pub(crate) fn begin_client_replay(&mut self, relay: bool) {
        self.replay_through = if relay {
            self.send.back().map(|slot| slot.record.seq)
        } else {
            None
        };
        // Every carried slot becomes due as soon as it fits the new path,
        // even if its last send on the previous path was only a moment ago.
        for slot in &mut self.send {
            slot.sent = false;
        }
    }

    fn client_window(&self) -> usize {
        self.server_window(self.replay_through.map(|_| 64 * 1024))
    }

    /// Records that can go out now.
    ///
    /// `all` ignores the retransmit timer and re-sends every unacknowledged
    /// record, which is exactly what a path switch needs.
    pub fn sendable(&mut self, now_ms: u64, rto_ms: u64, all: bool) -> Vec<Outgoing> {
        let mut out = Vec::new();
        let count = self.client_window();
        for slot in self.send.iter_mut().take(count) {
            let due = all || !slot.sent || now_ms.saturating_sub(slot.last_sent_ms) >= rto_ms;
            if !due {
                continue;
            }
            if slot.attempts > 0 {
                self.retransmits += 1;
            }
            slot.sent = true;
            slot.attempts += 1;
            slot.last_sent_ms = now_ms;
            out.push(slot.record.clone());
        }
        out
    }

    /// Current cumulative ack and selective-ack bitmap to attach to outgoing
    /// records.
    ///
    /// Bit `k` (`0..32`) is set when sequence `recv_next + 1 + k` (i.e.
    /// `ack + 2 + k`) has been received out of order while waiting for
    /// `recv_next`.
    pub fn ack_state(&self) -> (u64, u32) {
        let ack = self.recv_next.saturating_sub(1);
        if self.recv_out_of_order.is_empty() {
            return (ack, 0);
        }
        let base = self.recv_next.saturating_add(1);
        let mut bits = 0u32;
        for &seq in self.recv_out_of_order.keys() {
            let Some(offset) = seq.checked_sub(base) else {
                continue;
            };
            if offset >= 32 {
                break;
            }
            bits |= 1u32 << offset;
        }
        (ack, bits)
    }

    /// Feeds one received data or ack record.
    pub fn on_record(&mut self, record: Incoming, now_ms: u64) -> Result<(), SessionError> {
        self.apply_peer_ack(record.ack);
        match record.kind {
            IncomingKind::Data => self.accept_data(record, now_ms),
            // An acknowledgement concerns the opposite direction. It
            // neither creates nor cancels the ack owed for incoming data.
            IncomingKind::Ack | IncomingKind::Control => Ok(()),
        }
    }

    /// Whether an acknowledgement should be sent now rather than waiting for
    /// something to piggyback on.
    pub fn should_ack(&mut self, now_ms: u64, delay_ms: u64) -> bool {
        if !self.ack_due {
            return false;
        }
        if now_ms.saturating_sub(self.last_ack_at_ms) >= delay_ms {
            self.ack_due = false;
            self.last_ack_at_ms = now_ms;
            true
        } else {
            false
        }
    }

    /// The earliest time [`Self::sendable`] or [`Self::should_ack`] will have
    /// something to do with these timers, or `None` when nothing is pending.
    ///
    /// A driver sleeps until this instead of polling on a fixed tick. A record
    /// that was never sent is due at once (`0`).
    pub fn next_deadline(&self, rto_ms: u64, ack_delay_ms: u64) -> Option<u64> {
        let retransmit = self
            .send
            .iter()
            .take(self.client_window())
            .map(|slot| {
                if slot.sent {
                    slot.last_sent_ms.saturating_add(rto_ms)
                } else {
                    0
                }
            })
            .min();
        let ack = self
            .ack_due
            .then(|| self.last_ack_at_ms.saturating_add(ack_delay_ms));
        match (retransmit, ack) {
            (Some(a), Some(b)) => Some(a.min(b)),
            (a, b) => a.or(b),
        }
    }

    /// Drains frames that are ready for the application.
    pub fn take_deliveries(&mut self) -> Vec<AppFrame> {
        self.delivered_bytes = 0;
        std::mem::take(&mut self.deliveries)
    }

    /// Whether in-order records are still queued because the last drain
    /// reached [`MAX_DRAIN_BYTES`]. Call [`Self::drain_ready`] (after taking
    /// the deliveries) to hand them on.
    pub fn has_ready(&self) -> bool {
        self.recv_out_of_order.contains_key(&self.recv_next)
    }

    /// Delivers queued in-order records until the drain budget is reached
    /// (ADR-211). The frames land in [`Self::take_deliveries`].
    ///
    /// Each drain that moves the receive position asks for another
    /// acknowledgement: an earlier one may already have gone out for the
    /// position before it, and the peer must not wait for unrelated traffic
    /// to learn of the rest.
    pub fn drain_ready(&mut self) -> Result<(), SessionError> {
        while self.delivered_bytes < MAX_DRAIN_BYTES {
            let next = self.recv_next;
            let Some(pending) = self.recv_out_of_order.remove(&next) else {
                break;
            };
            self.recv_bytes = self.recv_bytes.saturating_sub(pending.payload.len());
            self.deliver_pending(pending)?;
            self.recv_next += 1;
            self.ack_due = true;
        }
        Ok(())
    }

    /// Whether an unacknowledged record from `seq` on carries a compressed
    /// frame: what a resume from that position would send again (ADR-211).
    pub fn has_compressed_from(&self, seq: u64) -> bool {
        self.send
            .iter()
            .any(|slot| slot.record.compressed && slot.record.seq >= seq)
    }

    fn apply_peer_ack(&mut self, ack: u64) {
        if self.replay_through.is_some_and(|through| ack >= through) {
            self.replay_through = None;
        }
        if ack > self.peer_ack {
            self.peer_ack = ack;
        }
        while let Some(front) = self.send.front() {
            if front.record.seq <= ack {
                let slot = self.send.pop_front().expect("front exists");
                self.send_bytes = self.send_bytes.saturating_sub(slot.record.payload.len());
            } else {
                break;
            }
        }
    }

    fn accept_data(&mut self, record: Incoming, now_ms: u64) -> Result<(), SessionError> {
        let seq = record.seq;
        if seq < self.recv_next {
            // Already delivered: an acknowledgement may have been lost, so ask
            // for another one but never deliver twice.
            self.ack_due = true;
            self.last_ack_at_ms = now_ms;
            return Ok(());
        }
        if seq == self.recv_next {
            self.ack_due = true;
            // A record already queued at this position (a drain stopped at
            // its budget) is a duplicate: the queued copy goes first.
            if !self.recv_out_of_order.contains_key(&seq) {
                self.deliver(record)?;
                self.recv_next += 1;
            }
            return self.drain_ready();
        }
        if self.recv_out_of_order.contains_key(&seq) {
            // A duplicate of a record already queued: counted once.
            self.ack_due = true;
            return Ok(());
        }
        // A gap: keep it until the missing sequence arrives.
        if self.recv_bytes + record.payload.len() > self.max_recv_bytes {
            self.ack_due = true;
            return Err(SessionError::ReceiveWindowFull);
        }
        self.recv_bytes += record.payload.len();
        self.recv_out_of_order.insert(
            seq,
            Pending {
                binary: record.binary,
                compressed: record.compressed,
                msg_id: record.msg_id,
                frag_index: record.frag_index,
                frag_last: record.frag_last,
                payload: record.payload,
            },
        );
        self.ack_due = true;
        Ok(())
    }

    fn deliver(&mut self, record: Incoming) -> Result<(), SessionError> {
        self.deliver_pending(Pending {
            binary: record.binary,
            compressed: record.compressed,
            msg_id: record.msg_id,
            frag_index: record.frag_index,
            frag_last: record.frag_last,
            payload: record.payload,
        })
    }

    fn deliver_pending(&mut self, pending: Pending) -> Result<(), SessionError> {
        if pending.frag_index == 0 && pending.frag_last {
            let frame = complete_frame(pending.binary, pending.compressed, pending.payload)?;
            self.push_delivery(frame);
            return Ok(());
        }
        if pending.frag_index == 0 {
            self.reassembly_bytes += pending.payload.len();
            self.reassembly.insert(
                pending.msg_id,
                Reassembly {
                    binary: pending.binary,
                    compressed: pending.compressed,
                    buffer: pending.payload,
                    expected: 1,
                    done: false,
                },
            );
            self.trim_reassembly()?;
            return Ok(());
        }
        let Some(part) = self.reassembly.get_mut(&pending.msg_id) else {
            return Err(SessionError::Protocol("fragment without a first fragment"));
        };
        if pending.frag_index != part.expected {
            return Err(SessionError::Protocol("fragment arrived out of order"));
        }
        // A compressed frame is never longer than the frame limit before it
        // is inflated (the sender compresses only frames within it, and only
        // when they shrink), so one that would grow past it is refused before
        // its buffer is extended.
        if part.compressed && part.buffer.len() + pending.payload.len() > DEFAULT_MAX_FRAME_BYTES {
            let held = part.buffer.len();
            self.reassembly.remove(&pending.msg_id);
            self.reassembly_bytes = self.reassembly_bytes.saturating_sub(held);
            return Err(SessionError::Protocol("a compressed frame is too long"));
        }
        part.buffer.extend_from_slice(&pending.payload);
        part.expected += 1;
        self.reassembly_bytes += pending.payload.len();
        if pending.frag_last {
            part.done = true;
        }
        if part.done {
            let part = self
                .reassembly
                .remove(&pending.msg_id)
                .expect("part exists");
            self.reassembly_bytes = self.reassembly_bytes.saturating_sub(part.buffer.len());
            let frame = complete_frame(part.binary, part.compressed, part.buffer)?;
            self.push_delivery(frame);
        }
        self.trim_reassembly()?;
        Ok(())
    }

    fn push_delivery(&mut self, frame: AppFrame) {
        self.delivered_bytes += frame.payload.len();
        self.deliveries.push(frame);
    }

    fn trim_reassembly(&mut self) -> Result<(), SessionError> {
        if self.reassembly_bytes <= self.max_reassembly_bytes {
            return Ok(());
        }
        // A peer that never completes a frame cannot be allowed to grow memory
        // without bound. Drop the oldest partial frame; its retransmission will
        // arrive again after this side reports a gap.
        if let Some(key) = self.reassembly.keys().next().copied() {
            if let Some(part) = self.reassembly.remove(&key) {
                self.reassembly_bytes = self.reassembly_bytes.saturating_sub(part.buffer.len());
            }
        }
        Err(SessionError::ReceiveWindowFull)
    }
}

/// A whole received frame, inflated when its sender compressed it.
///
/// A frame that does not inflate, or would grow past the frame limit, is a
/// protocol violation: only an authenticated peer can have sent it.
fn complete_frame(
    binary: bool,
    compressed: bool,
    payload: Vec<u8>,
) -> Result<AppFrame, SessionError> {
    let payload = if compressed {
        crate::compress::inflate(&payload)
            .ok_or(SessionError::Protocol("a compressed frame did not inflate"))?
    } else {
        payload
    };
    Ok(AppFrame {
        binary,
        compressed: false,
        payload,
    })
}

/// One received record, decoupled from the wire type.
#[derive(Clone, Debug)]
pub struct Incoming {
    /// Data, control or ack.
    pub kind: IncomingKind,
    /// Whether a data frame is binary.
    pub binary: bool,
    /// Whether a data frame is deflate-compressed (ADR-211).
    pub compressed: bool,
    /// Message id.
    pub msg_id: u64,
    /// Fragment index.
    pub frag_index: u16,
    /// Last-fragment flag.
    pub frag_last: bool,
    /// Per-direction sequence (0 for control and ack).
    pub seq: u64,
    /// Sender's cumulative ack.
    pub ack: u64,
    /// Sender's ack bitmap.
    pub ack_bits: u32,
    /// Payload.
    pub payload: Vec<u8>,
}

/// Why a record was received.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IncomingKind {
    /// Application data.
    Data,
    /// Transport control.
    Control,
    /// A bare acknowledgement.
    Ack,
}

/// Session-layer failures.
#[derive(Clone, Debug, PartialEq, Eq, thiserror::Error)]
pub enum SessionError {
    /// The retransmit window is full; the caller must wait for an ack.
    #[error("retransmit window is full")]
    Backpressure,
    /// The application frame exceeds the configured maximum.
    #[error("frame is {got} bytes, maximum is {max}")]
    FrameTooLarge {
        /// Bytes offered.
        got: usize,
        /// Ceiling.
        max: usize,
    },
    /// Out-of-order or reassembly budget exhausted.
    #[error("receive window is full")]
    ReceiveWindowFull,
    /// The peer sent something that violates the record grammar.
    #[error("session protocol violation: {0}")]
    Protocol(&'static str),
    /// The resume ticket could not be parsed.
    #[error("resume ticket is malformed")]
    BadTicket,
}

impl SessionLayer {
    /// Bound replies and resume replays as well as downloads. Charge
    /// tiny records for their padding and framing too.
    fn server_window(&self, relay_bytes: Option<usize>) -> usize {
        let Some(limit) = relay_bytes else {
            return self.send.len();
        };
        let mut bytes = 0;
        self.send
            .iter()
            .take(192)
            .take_while(|slot| {
                bytes += slot.record.payload.len().max(512);
                bytes <= limit
            })
            .count()
    }

    /// Returns the eligible records and whether the last one is being sent
    /// for the first time on any path (an unambiguous RTT sample).
    pub(crate) fn server_sendable(
        &mut self,
        relay_bytes: Option<usize>,
        now_ms: u64,
        due_at: impl Fn(&Outgoing) -> Option<u64>,
    ) -> (Vec<Outgoing>, bool) {
        let count = self.server_window(relay_bytes);
        let mut records = Vec::new();
        let mut fresh = false;
        for slot in self.send.iter_mut().take(count) {
            if !due_at(&slot.record).is_some_and(|at| at <= now_ms) {
                continue;
            }
            fresh = !slot.sent;
            if slot.sent {
                self.retransmits += 1;
            }
            slot.sent = true;
            slot.attempts += 1;
            records.push(slot.record.clone());
        }
        (records, fresh)
    }

    /// Use exactly the same eligible prefix for scheduling. An unsent slot
    /// beyond it waits for an acknowledgement, not a timer that spins.
    pub(crate) fn server_deadline(
        &self,
        relay_bytes: Option<usize>,
        ack_delay_ms: u64,
        due_at: impl Fn(&Outgoing) -> Option<u64>,
    ) -> Option<u64> {
        self.send
            .iter()
            .take(self.server_window(relay_bytes))
            .filter_map(|slot| due_at(&slot.record))
            .chain(
                self.ack_due
                    .then(|| self.last_ack_at_ms.saturating_add(ack_delay_ms)),
            )
            .min()
    }
}

/// How full the retransmit buffer may be, in bytes, once a download frame has
/// joined it: one frame of the largest size and 256 KiB more.
///
/// Everything retained counts, whoever sent it. The rest of
/// [`DEFAULT_WINDOW_BYTES`] stays free for replies and live output, and a
/// reply queued behind download bytes never waits for more than this much.
#[cfg(any(feature = "native", test))]
pub const DOWNLOAD_WINDOW_BYTES: usize = DEFAULT_MAX_FRAME_BYTES + 256 * 1024;

/// The same limit in records, a quarter of [`DEFAULT_WINDOW_RECORDS`].
#[cfg(any(feature = "native", test))]
pub const DOWNLOAD_WINDOW_RECORDS: usize = DEFAULT_WINDOW_RECORDS / 4;

#[cfg(any(feature = "native", test))]
impl SessionLayer {
    /// Whether a download frame of `payload_len` bytes may join the retransmit
    /// window now: it fits, and leaves everything retained within
    /// [`DOWNLOAD_WINDOW_BYTES`] and [`DOWNLOAD_WINDOW_RECORDS`].
    pub fn has_room_for_download(&self, payload_len: usize) -> bool {
        self.has_room_for_download_with_limit(payload_len, DOWNLOAD_WINDOW_BYTES)
    }

    pub(crate) fn has_room_for_download_with_limit(
        &self,
        payload_len: usize,
        limit: usize,
    ) -> bool {
        let fragments = payload_len.div_ceil(MAX_FRAGMENT_BYTES).max(1);
        self.has_room_for(payload_len)
            && self.send.len() + fragments <= DOWNLOAD_WINDOW_RECORDS
            && self.send_bytes + payload_len <= limit.min(DOWNLOAD_WINDOW_BYTES)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(binary: bool, payload: Vec<u8>) -> Incoming {
        Incoming {
            kind: IncomingKind::Data,
            binary,
            compressed: false,
            msg_id: 1,
            frag_index: 0,
            frag_last: true,
            seq: 0,
            ack: 0,
            ack_bits: 0,
            payload,
        }
    }

    #[test]
    fn frames_deliver_in_order() {
        let mut sender = SessionLayer::new();
        let mut receiver = SessionLayer::new();
        sender.enqueue(AppFrame::text("one"), 0).unwrap();
        sender.enqueue(AppFrame::text("two"), 0).unwrap();
        for record in sender.sendable(0, 100, false) {
            let mut incoming = data(false, record.payload.to_vec());
            incoming.seq = record.seq;
            incoming.msg_id = record.msg_id;
            incoming.ack = receiver.ack_state().0;
            receiver.on_record(incoming, 0).unwrap();
            sender
                .on_record(
                    Incoming {
                        kind: IncomingKind::Ack,
                        binary: false,
                        compressed: false,
                        msg_id: 0,
                        frag_index: 0,
                        frag_last: true,
                        seq: 0,
                        ack: receiver.ack_state().0,
                        ack_bits: 0,
                        payload: Vec::new(),
                    },
                    0,
                )
                .unwrap();
        }
        let delivered = receiver.take_deliveries();
        assert_eq!(delivered.len(), 2);
        assert_eq!(delivered[0].as_text(), Some("one"));
        assert_eq!(delivered[1].as_text(), Some("two"));
        assert_eq!(sender.unacked_records(), 0);
    }

    #[test]
    fn a_crossing_ack_does_not_cancel_or_delay_the_ack_for_data() {
        let mut layer = SessionLayer::new();
        let mut incoming = data(false, b"reply".to_vec());
        incoming.seq = 1;
        incoming.msg_id = 1;
        layer.on_record(incoming, 10).unwrap();
        let mut ack = data(false, Vec::new());
        ack.kind = IncomingKind::Ack;
        ack.seq = 0;
        layer.on_record(ack, 35).unwrap();
        assert_eq!(layer.next_deadline(250, 40), Some(40));
        assert!(layer.should_ack(40, 40));
        assert_eq!(layer.next_deadline(250, 40), None);
    }

    #[test]
    fn loss_is_repaired_by_retransmission() {
        let mut sender = SessionLayer::new();
        let mut receiver = SessionLayer::new();
        sender.enqueue(AppFrame::text("a"), 0).unwrap();
        sender.enqueue(AppFrame::text("b"), 0).unwrap();
        let records = sender.sendable(0, 100, false);
        // Drop the first record on the floor.
        let mut incoming = data(false, records[1].payload.to_vec());
        incoming.seq = records[1].seq;
        incoming.ack = receiver.ack_state().0;
        receiver.on_record(incoming, 0).unwrap();
        assert!(receiver.take_deliveries().is_empty());
        // The acknowledgement reports seq 1 missing, so the sender keeps it.
        let acked = receiver.ack_state().0;
        assert_eq!(acked, 0);
        sender
            .on_record(
                Incoming {
                    kind: IncomingKind::Ack,
                    binary: false,
                    compressed: false,
                    msg_id: 0,
                    frag_index: 0,
                    frag_last: true,
                    seq: 0,
                    ack: acked,
                    ack_bits: receiver.ack_state().1,
                    payload: Vec::new(),
                },
                0,
            )
            .unwrap();
        assert_eq!(sender.unacked_records(), 2);
        let retransmit = sender.sendable(150, 100, false);
        assert_eq!(retransmit.len(), 2);
        for record in retransmit {
            let mut incoming = data(false, record.payload.to_vec());
            incoming.seq = record.seq;
            incoming.ack = receiver.ack_state().0;
            receiver.on_record(incoming, 150).unwrap();
        }
        let delivered = receiver.take_deliveries();
        assert_eq!(delivered.len(), 2);
        assert_eq!(delivered[0].as_text(), Some("a"));
        assert_eq!(delivered[1].as_text(), Some("b"));
    }

    #[test]
    fn reordering_and_duplication_deliver_once_in_order() {
        let mut sender = SessionLayer::new();
        let mut receiver = SessionLayer::new();
        for index in 0..4 {
            sender
                .enqueue(AppFrame::text(format!("{index}")), 0)
                .unwrap();
        }
        let records = sender.sendable(0, 100, false);
        let order = [2usize, 0, 3, 1];
        for index in order {
            let record = &records[index];
            let mut incoming = data(false, record.payload.to_vec());
            incoming.seq = record.seq;
            receiver.on_record(incoming, 0).unwrap();
            // Duplicate it too; the receiver must ignore the replay.
            let mut duplicate = data(false, record.payload.to_vec());
            duplicate.seq = record.seq;
            receiver.on_record(duplicate, 0).unwrap();
        }
        let delivered = receiver.take_deliveries();
        let text: Vec<_> = delivered
            .iter()
            .filter_map(|frame| frame.as_text())
            .collect();
        assert_eq!(text, ["0", "1", "2", "3"]);
        assert_eq!(receiver.ack_state().0, 4);
    }

    #[test]
    fn large_frames_are_fragmented_and_reassembled() {
        let mut sender = SessionLayer::new();
        let mut receiver = SessionLayer::new();
        let payload = vec![0xAB; MAX_FRAGMENT_BYTES * 2 + 17];
        sender
            .enqueue(AppFrame::binary(payload.clone()), 0)
            .unwrap();
        let records = sender.sendable(0, 100, false);
        assert_eq!(records.len(), 3);
        for record in records {
            let mut incoming = data(true, record.payload.to_vec());
            incoming.seq = record.seq;
            incoming.msg_id = record.msg_id;
            incoming.frag_index = record.frag_index;
            incoming.frag_last = record.frag_last;
            receiver.on_record(incoming, 0).unwrap();
        }
        let delivered = receiver.take_deliveries();
        assert_eq!(delivered.len(), 1);
        assert_eq!(delivered[0].payload, payload);
    }

    #[test]
    fn a_full_window_reports_backpressure() {
        let mut sender = SessionLayer::new().with_window(2, 1024 * 1024);
        sender.enqueue(AppFrame::text("a"), 0).unwrap();
        sender.enqueue(AppFrame::text("b"), 0).unwrap();
        assert_eq!(
            sender.enqueue(AppFrame::text("c"), 0).unwrap_err(),
            SessionError::Backpressure
        );
    }

    #[test]
    fn downloads_leave_most_of_the_window_to_everything_else() {
        // Limited by bytes: the largest frame fits an empty window, and what
        // is retained already counts whoever sent it.
        let mut sender = SessionLayer::new();
        assert!(sender.has_room_for_download(DEFAULT_MAX_FRAME_BYTES));
        sender
            .enqueue(AppFrame::binary(vec![0u8; DEFAULT_MAX_FRAME_BYTES]), 0)
            .unwrap();
        let left = DOWNLOAD_WINDOW_BYTES - DEFAULT_MAX_FRAME_BYTES;
        assert!(sender.has_room_for_download(left));
        assert!(!sender.has_room_for_download(left + 1));
        assert!(sender.has_room_for(DEFAULT_MAX_FRAME_BYTES));

        // Limited by records: small frames use up the count, not the bytes.
        let mut sender = SessionLayer::new();
        for _ in 0..DOWNLOAD_WINDOW_RECORDS {
            assert!(sender.has_room_for_download(1));
            sender.enqueue(AppFrame::text("x"), 0).unwrap();
        }
        assert!(!sender.has_room_for_download(1));
        assert!(sender.has_room_for(1));

        // An acknowledgement makes room again.
        sender.apply_peer_position(2);
        assert!(sender.has_room_for_download(1));
    }

    #[test]
    fn resume_state_survives_a_new_layer() {
        let mut sender = SessionLayer::new();
        sender.enqueue(AppFrame::text("a"), 0).unwrap();
        sender.enqueue(AppFrame::text("b"), 0).unwrap();
        let (recv_next, next_seq) = sender.resume_state();
        assert_eq!((recv_next, next_seq), (1, 3));
        let mut resumed = SessionLayer::new();
        resumed.set_resume_state(recv_next, next_seq);
        resumed.enqueue(AppFrame::text("c"), 0).unwrap();
        let records = resumed.sendable(0, 100, false);
        assert_eq!(records[0].seq, 3);
    }

    #[test]
    fn ticket_round_trips() {
        let ticket = ResumeTicket {
            session_id: [7u8; SESSION_ID_LEN],
            token: [9u8; TOKEN_LEN],
        };
        assert_eq!(ResumeTicket::decode(&ticket.encode()).unwrap(), ticket);
        assert_eq!(
            ResumeTicket::decode("nope").unwrap_err(),
            SessionError::BadTicket
        );
    }

    #[test]
    fn ack_state_reports_out_of_order_sack_bits_without_overflow() {
        let mut receiver = SessionLayer::new();
        // In-order packet 1 advances recv_next to 2; ack = 1, bits = 0.
        let mut p1 = data(false, b"one".to_vec());
        p1.seq = 1;
        p1.msg_id = 1;
        receiver.on_record(p1, 0).unwrap();
        assert_eq!(receiver.ack_state(), (1, 0));

        // Packet 2 is missing. Packets 3, 5, 34 (offset 0, 2, 31) and 40 (offset 37 >= 32)
        // arrive out of order: bits 0, 2, 31 must be set and offset >= 32 must not overflow.
        for seq in [3u64, 5, 34, 40] {
            let mut pkt = data(false, format!("p{seq}").into_bytes());
            pkt.seq = seq;
            pkt.msg_id = seq;
            receiver.on_record(pkt, 0).unwrap();
        }
        assert_eq!(receiver.ack_state(), (1, (1 << 0) | (1 << 2) | (1 << 31)));
    }
    /// Feeds every sendable record of `sender` to `receiver`, in order.
    fn pass_all(
        sender: &mut SessionLayer,
        receiver: &mut SessionLayer,
    ) -> Result<(), SessionError> {
        for record in sender.sendable(0, 100, false) {
            let mut incoming = data(record.binary, record.payload.to_vec());
            incoming.compressed = record.compressed;
            incoming.seq = record.seq;
            incoming.msg_id = record.msg_id;
            incoming.frag_index = record.frag_index;
            incoming.frag_last = record.frag_last;
            receiver.on_record(incoming, 0)?;
        }
        Ok(())
    }

    #[cfg(feature = "native")]
    #[test]
    fn a_compressed_frame_spanning_fragments_arrives_inflated() {
        // Large and only partly repetitive, so it still needs several
        // fragments once compressed.
        let mut text = String::new();
        let mut state = 0x2545_f491_4f6c_dd1du64;
        while text.len() < DEFAULT_MAX_FRAME_BYTES - 64 {
            state ^= state << 13;
            state ^= state >> 7;
            state ^= state << 17;
            text.push_str(&format!("{{\"seq\":{},\"n\":\"{state:x}\"}},", text.len()));
        }
        let original = AppFrame::text(text);
        let packed = crate::compress::deflate_frame(original.clone());
        assert!(packed.compressed);
        assert!(packed.payload.len() > MAX_FRAGMENT_BYTES, "spans fragments");

        let mut sender = SessionLayer::new();
        let mut receiver = SessionLayer::new();
        sender.enqueue(packed.clone(), 0).unwrap();
        let records = sender.sendable(0, 100, false);
        assert!(records.len() > 1 && records.iter().all(|record| record.compressed));
        let mut sender = SessionLayer::new();
        sender.enqueue(packed, 0).unwrap();
        pass_all(&mut sender, &mut receiver).unwrap();
        assert_eq!(receiver.take_deliveries(), vec![original]);
    }

    #[test]
    fn a_compressed_frame_that_does_not_inflate_is_a_protocol_error() {
        let mut sender = SessionLayer::new();
        let mut receiver = SessionLayer::new();
        sender
            .enqueue(
                AppFrame {
                    binary: false,
                    compressed: true,
                    payload: b"not deflate at all".to_vec(),
                },
                0,
            )
            .unwrap();
        assert_eq!(
            pass_all(&mut sender, &mut receiver),
            Err(SessionError::Protocol("a compressed frame did not inflate"))
        );
        assert!(receiver.take_deliveries().is_empty());
    }

    /// A single-fragment compressed record at `seq`: `len` bytes of one
    /// repeated letter after an index, so it inflates to `len` from a few
    /// hundred bytes.
    fn compressed_record(seq: u64, len: usize) -> Incoming {
        let mut plain = format!("{seq:06}").into_bytes();
        plain.resize(len, b'x');
        let mut record = data(false, miniz_oxide::deflate::compress_to_vec(&plain, 1));
        record.compressed = true;
        record.seq = seq;
        record.msg_id = seq;
        record
    }

    #[test]
    fn a_closed_gap_inflates_a_bounded_amount_per_drain() {
        // Twenty frames that inflate to just under the frame limit each
        // (about 10 MiB in all) arrive behind a gap, a few KiB on the wire.
        const FRAMES: u64 = 20;
        let len = DEFAULT_MAX_FRAME_BYTES - 64;
        let mut receiver = SessionLayer::new();
        for seq in 2..=FRAMES {
            receiver.on_record(compressed_record(seq, len), 0).unwrap();
        }
        assert!(receiver.recv_bytes < 256 * 1024, "{}", receiver.recv_bytes);
        assert!(receiver.take_deliveries().is_empty());

        // The gap closes: one drain hands on at most its budget plus a frame.
        receiver.on_record(compressed_record(1, len), 0).unwrap();
        let mut delivered = Vec::new();
        let mut drains = 0;
        loop {
            let frames = receiver.take_deliveries();
            let bytes: usize = frames.iter().map(|frame| frame.payload.len()).sum();
            assert!(
                bytes <= MAX_DRAIN_BYTES + DEFAULT_MAX_FRAME_BYTES,
                "one drain delivered {bytes} bytes"
            );
            drains += 1;
            delivered.extend(frames);
            if !receiver.has_ready() {
                break;
            }
            // A retransmit of the record the drain stopped at is a duplicate:
            // the queued copy goes on (once), and the next drain starts.
            let held = receiver.recv_next();
            receiver.on_record(compressed_record(held, len), 0).unwrap();
        }
        assert!(drains > 1, "the burst was handed on in several drains");
        assert_eq!(delivered.len() as u64, FRAMES);
        for (index, frame) in delivered.iter().enumerate() {
            assert!(!frame.compressed);
            assert_eq!(frame.payload.len(), len);
            assert_eq!(&frame.payload[..6], format!("{:06}", index + 1).as_bytes());
        }
        assert_eq!(receiver.recv_next(), FRAMES + 1);
        assert_eq!(receiver.recv_bytes, 0);
    }

    #[test]
    fn a_duplicate_of_a_queued_record_is_counted_once() {
        let mut receiver = SessionLayer::new();
        let mut later = data(false, b"later".to_vec());
        later.seq = 3;
        later.msg_id = 3;
        receiver.on_record(later.clone(), 0).unwrap();
        receiver.on_record(later, 0).unwrap();
        assert_eq!(receiver.recv_bytes, 5);
    }

    #[test]
    fn a_compressed_frame_longer_than_the_frame_limit_is_refused_before_it_grows() {
        let mut receiver = SessionLayer::new();
        let fragments = DEFAULT_MAX_FRAME_BYTES / MAX_FRAGMENT_BYTES + 1;
        let mut refused = None;
        for index in 0..=fragments {
            let mut record = data(false, vec![0x55; MAX_FRAGMENT_BYTES]);
            record.compressed = true;
            record.seq = index as u64 + 1;
            record.msg_id = 9;
            record.frag_index = index as u16;
            record.frag_last = index == fragments;
            if let Err(error) = receiver.on_record(record, 0) {
                refused = Some((index, error));
                break;
            }
        }
        let (index, error) = refused.expect("refused");
        assert_eq!(
            error,
            SessionError::Protocol("a compressed frame is too long")
        );
        // Refused at the first fragment that would take it past the limit.
        assert!(index * MAX_FRAGMENT_BYTES <= DEFAULT_MAX_FRAME_BYTES);
        assert!((index + 1) * MAX_FRAGMENT_BYTES > DEFAULT_MAX_FRAME_BYTES);
        assert!(receiver.reassembly.is_empty());
        assert_eq!(receiver.reassembly_bytes, 0);
    }

    #[test]
    fn the_compressed_records_a_resume_would_send_again_are_found() {
        let mut sender = SessionLayer::new();
        sender.enqueue(AppFrame::text("plain"), 0).unwrap();
        sender
            .enqueue(
                AppFrame {
                    binary: false,
                    compressed: true,
                    payload: vec![1; 10],
                },
                0,
            )
            .unwrap();
        sender.enqueue(AppFrame::text("plain"), 0).unwrap();
        assert!(sender.has_compressed_from(1));
        assert!(sender.has_compressed_from(2));
        assert!(!sender.has_compressed_from(3));
        sender.apply_peer_position(3);
        assert!(!sender.has_compressed_from(1), "acknowledged");
    }

    #[test]
    fn an_uncompressed_frame_is_delivered_as_sent() {
        let mut sender = SessionLayer::new();
        let mut receiver = SessionLayer::new();
        sender.enqueue(AppFrame::text("plain"), 0).unwrap();
        pass_all(&mut sender, &mut receiver).unwrap();
        assert_eq!(receiver.take_deliveries(), vec![AppFrame::text("plain")]);
    }
}
