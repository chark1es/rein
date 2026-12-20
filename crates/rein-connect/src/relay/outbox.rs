//! One relay socket's outbound queues (ADR-089).
//!
//! Every socket has exactly one writer task, and everything the relay sends it
//! goes through one [`PeerSender`] into one [`Outbox`]. Nothing that enqueues
//! from a socket's read loop ever waits: an event either fits now or is
//! refused, so one slow socket cannot hold up the socket that sends to it, or
//! that socket's other sessions. Every queue is bounded.
//!
//! There are two lanes:
//!
//! - **Control** carries out-of-band events: errors, presence, snapshots and
//!   pairing notices, bounded by [`CONTROL_QUEUE_DEPTH`]. A socket that lets
//!   this lane fill is not reading at all; it is flagged
//!   [`PeerSender::overloaded`] and its socket task drops it.
//! - **Ordered** carries everything that belongs to a session, first in,
//!   first out: opens, data, closes, guest requests, chunks and cancels, and
//!   ping echoes. Payload-bearing frames are charged against a byte budget and
//!   an event cap and dropped when they do not fit (the Noise session layer
//!   retransmits session data). Lifecycle events have their own reserves: at
//!   most [`OPEN_ALLOWANCE`] pending opens (one more is refused, and the socket
//!   stays up), and at most [`LIFECYCLE_QUEUE_DEPTH`] pending closes and
//!   cancels, where a second close for a `conn_id` that already has one
//!   pending coalesces into it. A socket that overflows that reserve is not
//!   reading and is flagged overloaded. Because opens and closes share one
//!   queue, a `conn_id` that is closed and opened again arrives in that order.
//!
//! The writer takes control events first. Room is given back when an event
//! leaves the queue, so the accounting covers what is waiting, not the one
//! message being written. When the hub lets a socket go (released
//! explicitly with `PeerSender::release`, or every sender dropped), the
//! outbox ends at once instead of draining its backlog.

use std::collections::HashMap;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};

use rein_protocol::{RelayFrame, RelayFrameKind, RelayServerEvent};
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

/// How many control events one socket may have waiting.
pub const CONTROL_QUEUE_DEPTH: usize = 256;

/// How many closes and guest cancels one socket may have waiting.
pub const LIFECYCLE_QUEUE_DEPTH: usize = 256;

/// How many opens one daemon socket may have waiting. One more is refused
/// with `relay_backpressure` under its own `conn_id`; the socket stays up.
pub const OPEN_ALLOWANCE: usize = 64;

/// How many bytes waiting opens, closes and cancels may hold together. With
/// `conn_id`s capped at [`MAX_CONN_ID_BYTES`] at ingress this is never the
/// first limit reached in practice; it keeps the reserves byte-bounded anyway.
pub const LIFECYCLE_QUEUE_BYTES: usize = 256 * 1024;

/// The longest `conn_id` the relay accepts on any frame.
pub const MAX_CONN_ID_BYTES: usize = rein_protocol::RELAY_MAX_CONN_ID_BYTES;

/// The smallest per-socket byte budget the relay accepts, whatever the
/// configuration says.
pub const MIN_QUEUE_BYTES: usize = 64 * 1024;

/// What one charged frame costs a socket's budget: roughly its size on the
/// wire (base64 payload in JSON).
pub fn frame_cost(frame: &RelayFrame) -> usize {
    frame.payload.len().div_ceil(3) * 4 + frame.conn_id.len() + 64
}

/// What one charged frame costs a socket that writes data frames as binary
/// messages (ADR-211): a data frame costs exactly its binary size, `kind`
/// and `conn_id` length bytes, the `conn_id` and the payload. Any other
/// frame, and a data frame that goes as JSON anyway, costs [`frame_cost`].
pub fn frame_cost_on(frame: &RelayFrame, binary_data: bool) -> usize {
    let id = frame.conn_id.len();
    if binary_data && frame.kind == RelayFrameKind::Data && (1..=MAX_CONN_ID_BYTES).contains(&id) {
        frame.payload.len() + id + 2
    } else {
        frame_cost(frame)
    }
}

/// Which lane, and which reserve, an event uses.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Out of band, bounded by [`CONTROL_QUEUE_DEPTH`].
    Control,
    /// Ordered, charged against the budget; dropped when it does not fit.
    Data {
        /// Bytes charged.
        cost: usize,
    },
    /// Ordered, within [`OPEN_ALLOWANCE`].
    Open,
    /// Ordered, within [`LIFECYCLE_QUEUE_DEPTH`]; coalesces per `conn_id`.
    Close,
    /// Ordered, within [`LIFECYCLE_QUEUE_DEPTH`].
    Cancel,
}

/// The lane an event belongs in.
pub fn lane_of(event: &RelayServerEvent) -> Lane {
    match event {
        RelayServerEvent::Frame { frame } => match frame.kind {
            RelayFrameKind::Data
            | RelayFrameKind::GuestHttp
            | RelayFrameKind::GuestHttpChunk
            | RelayFrameKind::Ping => Lane::Data {
                cost: frame_cost(frame),
            },
            RelayFrameKind::Open => Lane::Open,
            RelayFrameKind::Close => Lane::Close,
            RelayFrameKind::GuestHttpCancel => Lane::Cancel,
            RelayFrameKind::Activity | RelayFrameKind::GuestHttpAdmit | RelayFrameKind::Hello => {
                Lane::Control
            }
        },
        _ => Lane::Control,
    }
}

/// What became of one event handed to a [`PeerSender`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enqueued {
    /// Waiting for the writer (or merged into an identical close).
    Queued,
    /// It did not fit and was not queued. For the control lane and the
    /// close reserve this also flags the socket as overloaded.
    Dropped,
    /// The socket is gone.
    Gone,
}

/// What a wait for room ended with.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Charge {
    Charged,
    Full,
    Closed,
}

/// What one ordered entry holds of its socket's reserves.
#[derive(Debug)]
enum Held {
    Data(usize),
    Open {
        bytes: usize,
    },
    /// A close of one session of a `conn_id`: `epoch` tells it apart from a
    /// close of a later session that reused the id.
    Close {
        conn_id: String,
        epoch: u64,
        bytes: usize,
    },
    Cancel {
        bytes: usize,
    },
}

/// The room one socket's ordered lane has left.
///
/// One lock covers every count and every check-and-hold, so "full" is always
/// read from the same state the writer releases into: a queue that drained is
/// never reported full afterwards.
#[derive(Debug)]
pub struct SendBudget {
    bytes_cap: usize,
    events_cap: usize,
    state: Mutex<State>,
    /// Wakes capacity waiters: room was freed, or the socket is gone.
    freed: Notify,
    /// Wakes the writer when the socket is let go while senders remain.
    gone: Notify,
    /// The socket writes data frames as binary messages, so they are charged
    /// at their binary size (ADR-211). Set once, before the socket is used.
    binary_data: AtomicBool,
}

#[derive(Debug, Default)]
struct State {
    bytes: usize,
    events: usize,
    opens: usize,
    lifecycle: usize,
    lifecycle_bytes: usize,
    /// `conn_id`s whose latest session has a close waiting, with that close's
    /// epoch. An open removes its `conn_id`, so a later close is new.
    closing: HashMap<String, u64>,
    next_epoch: u64,
    /// The socket is gone (its writer ended) or was let go by the hub; nothing
    /// queued now will be written and nothing will free room again.
    closed: bool,
    /// Callers waiting in [`SendBudget::charge_until`].
    waiting: usize,
}

impl SendBudget {
    /// A budget of `bytes` (at least [`MIN_QUEUE_BYTES`]) and `events` (at
    /// least one).
    pub fn new(bytes: usize, events: usize) -> Arc<Self> {
        Arc::new(Self {
            bytes_cap: bytes.max(MIN_QUEUE_BYTES),
            events_cap: events.max(1),
            state: Mutex::default(),
            freed: Notify::new(),
            gone: Notify::new(),
            binary_data: AtomicBool::new(false),
        })
    }

    /// What `frame` costs this socket: see [`frame_cost_on`].
    pub fn cost(&self, frame: &RelayFrame) -> usize {
        frame_cost_on(frame, self.binary_data.load(Ordering::Relaxed))
    }

    /// The lane `event` uses on this socket, with a data frame charged at
    /// the size this socket writes it.
    fn lane(&self, event: &RelayServerEvent) -> Lane {
        match (lane_of(event), event) {
            (Lane::Data { .. }, RelayServerEvent::Frame { frame }) => Lane::Data {
                cost: self.cost(frame),
            },
            (lane, _) => lane,
        }
    }

    fn state(&self) -> std::sync::MutexGuard<'_, State> {
        self.state
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The byte capacity.
    pub fn capacity(&self) -> usize {
        self.bytes_cap
    }

    /// Charged bytes waiting right now.
    pub fn queued(&self) -> usize {
        self.state().bytes
    }

    /// Charged events waiting right now.
    pub fn queued_events(&self) -> usize {
        self.state().events
    }

    /// Closes and cancels waiting right now.
    pub fn queued_lifecycle(&self) -> usize {
        self.state().lifecycle
    }

    /// Opens waiting right now.
    pub fn queued_opens(&self) -> usize {
        self.state().opens
    }

    /// How many callers are waiting for room.
    pub fn waiting(&self) -> usize {
        self.state().waiting
    }

    fn fits(&self, state: &State, cost: usize) -> bool {
        state.events < self.events_cap
            && (state.bytes == 0 || state.bytes.saturating_add(cost) <= self.bytes_cap)
    }

    /// Charges `cost` if it fits now. An empty queue always takes one event,
    /// however large, so a frame the size limit allows can always be sent.
    pub fn try_charge(&self, cost: usize) -> bool {
        let mut state = self.state();
        if state.closed || !self.fits(&state, cost) {
            return false;
        }
        state.bytes = state.bytes.saturating_add(cost);
        state.events += 1;
        true
    }

    /// Charges `cost`, waiting until `deadline` for room. Only callers that
    /// own their task (a guest exchange's HTTP request) may wait; a socket's
    /// read loop never does. A socket that closes wakes every waiter at once.
    async fn charge_until(&self, cost: usize, deadline: Instant) -> Charge {
        loop {
            // Registered before the check, so a release or a close between
            // the check and the wait still wakes this waiter.
            let freed = self.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            {
                let mut state = self.state();
                if state.closed {
                    return Charge::Closed;
                }
                if self.fits(&state, cost) {
                    state.bytes = state.bytes.saturating_add(cost);
                    state.events += 1;
                    return Charge::Charged;
                }
                state.waiting += 1;
            }
            // Uncounted however the wait ends, a cancelled caller included.
            let counted = Waiting(self);
            let woke = tokio::time::timeout_at(deadline, freed).await;
            drop(counted);
            if woke.is_err() {
                let state = self.state();
                if state.closed {
                    return Charge::Closed;
                }
                drop(state);
                return if self.try_charge(cost) {
                    Charge::Charged
                } else {
                    Charge::Full
                };
            }
        }
    }

    /// Gives back one charged event.
    pub fn release(&self, cost: usize) {
        {
            let mut state = self.state();
            state.bytes = state.bytes.saturating_sub(cost);
            state.events = state.events.saturating_sub(1);
        }
        self.freed.notify_waiters();
    }

    fn lifecycle_fits(state: &State, bytes: usize) -> bool {
        state.lifecycle_bytes.saturating_add(bytes) <= LIFECYCLE_QUEUE_BYTES
    }

    fn try_hold_open(&self, conn_id: &str, bytes: usize) -> Option<Held> {
        let mut state = self.state();
        if state.opens >= OPEN_ALLOWANCE || !Self::lifecycle_fits(&state, bytes) {
            return None;
        }
        state.opens += 1;
        state.lifecycle_bytes += bytes;
        // A new session of this conn_id: its close, when it comes, is a new
        // close, not one to merge into the previous session's.
        state.closing.remove(conn_id);
        Some(Held::Open { bytes })
    }

    /// Holds room for a close. `Ok(None)` when a close of the same session is
    /// already waiting; `Err(())` when the reserve is full.
    fn try_hold_close(&self, conn_id: &str, bytes: usize) -> Result<Option<Held>, ()> {
        let mut state = self.state();
        if state.closing.contains_key(conn_id) {
            return Ok(None);
        }
        if state.lifecycle >= LIFECYCLE_QUEUE_DEPTH || !Self::lifecycle_fits(&state, bytes) {
            return Err(());
        }
        state.lifecycle += 1;
        state.lifecycle_bytes += bytes;
        state.next_epoch += 1;
        let epoch = state.next_epoch;
        state.closing.insert(conn_id.to_owned(), epoch);
        Ok(Some(Held::Close {
            conn_id: conn_id.to_owned(),
            epoch,
            bytes,
        }))
    }

    fn try_hold_cancel(&self, bytes: usize) -> Option<Held> {
        let mut state = self.state();
        if state.lifecycle >= LIFECYCLE_QUEUE_DEPTH || !Self::lifecycle_fits(&state, bytes) {
            return None;
        }
        state.lifecycle += 1;
        state.lifecycle_bytes += bytes;
        Some(Held::Cancel { bytes })
    }

    fn release_held(&self, held: &Held) {
        if let Held::Data(cost) = held {
            return self.release(*cost);
        }
        let mut state = self.state();
        match held {
            Held::Data(_) => {}
            Held::Open { bytes } => {
                state.opens = state.opens.saturating_sub(1);
                state.lifecycle_bytes = state.lifecycle_bytes.saturating_sub(*bytes);
            }
            Held::Close {
                conn_id,
                epoch,
                bytes,
            } => {
                state.lifecycle = state.lifecycle.saturating_sub(1);
                state.lifecycle_bytes = state.lifecycle_bytes.saturating_sub(*bytes);
                if state.closing.get(conn_id) == Some(epoch) {
                    state.closing.remove(conn_id);
                }
            }
            Held::Cancel { bytes } => {
                state.lifecycle = state.lifecycle.saturating_sub(1);
                state.lifecycle_bytes = state.lifecycle_bytes.saturating_sub(*bytes);
            }
        }
    }

    /// Lifecycle bytes waiting right now.
    pub fn queued_lifecycle_bytes(&self) -> usize {
        self.state().lifecycle_bytes
    }

    /// Whether the socket is gone or was let go.
    pub fn is_closed(&self) -> bool {
        self.state().closed
    }

    /// Marks the socket gone and wakes its writer and everyone waiting for
    /// room, however many senders are still held.
    fn close(&self) {
        self.state().closed = true;
        self.freed.notify_waiters();
        self.gone.notify_waiters();
    }
}

/// Counts one capacity waiter until dropped.
struct Waiting<'a>(&'a SendBudget);

impl Drop for Waiting<'_> {
    fn drop(&mut self) {
        let mut state = self.0.state();
        state.waiting = state.waiting.saturating_sub(1);
    }
}

/// One ordered entry.
#[derive(Debug)]
struct Queued {
    event: RelayServerEvent,
    held: Held,
}

/// The sending side of one socket. Cloning it is cheap; dropping the hub's
/// last clone ends the socket.
#[derive(Clone, Debug)]
pub struct PeerSender {
    control: mpsc::Sender<RelayServerEvent>,
    ordered: mpsc::UnboundedSender<Queued>,
    budget: Arc<SendBudget>,
    overloaded: Arc<Notify>,
}

/// The receiving side of one socket, read only by its writer (and by tests).
#[derive(Debug)]
pub struct Outbox {
    control: mpsc::Receiver<RelayServerEvent>,
    ordered: mpsc::UnboundedReceiver<Queued>,
    budget: Arc<SendBudget>,
    /// The socket asked for binary data frames (ADR-211).
    binary_data: bool,
}

/// A new socket's queues: a byte budget of `bytes` and at most `events`
/// charged events waiting.
pub fn outbox(bytes: usize, events: usize) -> (PeerSender, Outbox) {
    let (control_tx, control_rx) = mpsc::channel(CONTROL_QUEUE_DEPTH);
    let (ordered_tx, ordered_rx) = mpsc::unbounded_channel();
    let budget = SendBudget::new(bytes, events);
    (
        PeerSender {
            control: control_tx,
            ordered: ordered_tx,
            budget: Arc::clone(&budget),
            overloaded: Arc::new(Notify::new()),
        },
        Outbox {
            control: control_rx,
            ordered: ordered_rx,
            budget,
            binary_data: false,
        },
    )
}

/// Room held in a socket's ordered lane for one charged event.
///
/// Dropping it unused gives the room back; [`Reservation::send`] queues the
/// event without another await, so a caller can check something in between
/// and still commit atomically.
#[derive(Debug)]
pub struct Reservation<'a> {
    sender: &'a PeerSender,
    cost: Option<usize>,
}

impl Reservation<'_> {
    /// Queues the event the room was held for.
    pub fn send(mut self, event: RelayServerEvent) -> Enqueued {
        match self.cost.take() {
            Some(cost) => self.sender.commit(event, Held::Data(cost)),
            None => self.sender.try_send(event),
        }
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if let Some(cost) = self.cost {
            self.sender.budget.release(cost);
        }
    }
}

impl PeerSender {
    /// Whether the socket's writer is gone, or the hub let the socket go.
    pub fn is_closed(&self) -> bool {
        self.control.is_closed() || self.budget.is_closed()
    }

    /// Lets the socket go: its writer stops without draining, and every
    /// caller waiting for room fails at once, even while other clones of this
    /// sender (a parked guest exchange's) are still held.
    pub fn release(&self) {
        self.budget.close();
    }

    /// This socket's budget.
    pub fn budget(&self) -> &Arc<SendBudget> {
        &self.budget
    }

    /// Fires once a reserve that only a non-reading socket can overflow did:
    /// the control lane or the close reserve.
    pub fn overloaded(&self) -> Arc<Notify> {
        Arc::clone(&self.overloaded)
    }

    /// Queues an event now or not at all. Never waits.
    pub fn try_send(&self, event: RelayServerEvent) -> Enqueued {
        if self.is_closed() {
            return Enqueued::Gone;
        }
        match self.budget.lane(&event) {
            Lane::Control => match self.control.try_send(event) {
                Ok(()) => Enqueued::Queued,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.overloaded.notify_one();
                    Enqueued::Dropped
                }
                Err(mpsc::error::TrySendError::Closed(_)) => Enqueued::Gone,
            },
            Lane::Data { cost } => {
                if !self.budget.try_charge(cost) {
                    return Enqueued::Dropped;
                }
                self.commit(event, Held::Data(cost))
            }
            Lane::Open => {
                let RelayServerEvent::Frame { frame } = &event else {
                    unreachable!("an open is a frame")
                };
                // Refusing one open is the open's problem, not the socket's.
                match self.budget.try_hold_open(&frame.conn_id, frame_cost(frame)) {
                    Some(held) => self.commit(event, held),
                    None => Enqueued::Dropped,
                }
            }
            Lane::Close => {
                let RelayServerEvent::Frame { frame } = event else {
                    unreachable!("a close is a frame")
                };
                // A close carries nothing but its conn_id, whatever the peer
                // put in it.
                let close = RelayFrame::close(frame.conn_id);
                match self
                    .budget
                    .try_hold_close(&close.conn_id, frame_cost(&close))
                {
                    Ok(Some(held)) => self.commit(RelayServerEvent::Frame { frame: close }, held),
                    Ok(None) => Enqueued::Queued,
                    Err(()) => {
                        self.overloaded.notify_one();
                        Enqueued::Dropped
                    }
                }
            }
            Lane::Cancel => {
                let RelayServerEvent::Frame { frame } = &event else {
                    unreachable!("a cancel is a frame")
                };
                match self.budget.try_hold_cancel(frame_cost(frame)) {
                    Some(held) => self.commit(event, held),
                    None => {
                        self.overloaded.notify_one();
                        Enqueued::Dropped
                    }
                }
            }
        }
    }

    /// Holds room for `event`, waiting until `deadline` for charged room.
    /// Other events need no waiting room and are queued by
    /// [`Reservation::send`] as [`PeerSender::try_send`] would.
    ///
    /// Answers `Err(Dropped)` when the deadline passed and `Err(Gone)` as soon
    /// as the socket is gone, even mid-wait.
    pub async fn reserve_until(
        &self,
        event: &RelayServerEvent,
        deadline: Instant,
    ) -> std::result::Result<Reservation<'_>, Enqueued> {
        if self.is_closed() {
            return Err(Enqueued::Gone);
        }
        let Lane::Data { cost } = self.budget.lane(event) else {
            return Ok(Reservation {
                sender: self,
                cost: None,
            });
        };
        match self.budget.charge_until(cost, deadline).await {
            Charge::Charged => Ok(Reservation {
                sender: self,
                cost: Some(cost),
            }),
            Charge::Full => Err(Enqueued::Dropped),
            Charge::Closed => Err(Enqueued::Gone),
        }
    }

    /// Fast path for routing a `Data` frame without recomputing `frame_cost`
    /// or losing the frame when the peer is gone or drops it.
    ///
    /// Returns `Ok(Enqueued::Queued)` when queued, `Ok(Enqueued::Dropped)`
    /// along with the frame when the peer's data budget is full (returned as
    /// `Err((Enqueued::Dropped, frame))`), or `Err((Enqueued::Gone, frame))`
    /// when the socket is gone.
    pub fn try_send_data(
        &self,
        frame: RelayFrame,
    ) -> std::result::Result<(), (Enqueued, RelayFrame)> {
        if self.is_closed() {
            return Err((Enqueued::Gone, frame));
        }
        let cost = self.budget.cost(&frame);
        if !self.budget.try_charge(cost) {
            return Err((Enqueued::Dropped, frame));
        }
        match self.ordered.send(Queued {
            event: RelayServerEvent::Frame { frame },
            held: Held::Data(cost),
        }) {
            Ok(()) => Ok(()),
            Err(mpsc::error::SendError(queued)) => {
                self.budget.release_held(&queued.held);
                let RelayServerEvent::Frame { frame } = queued.event else {
                    unreachable!("try_send_data only sends frames")
                };
                Err((Enqueued::Gone, frame))
            }
        }
    }

    /// Queues an ordered event whose room is already held.
    fn commit(&self, event: RelayServerEvent, held: Held) -> Enqueued {
        match self.ordered.send(Queued { event, held }) {
            Ok(()) => Enqueued::Queued,
            Err(mpsc::error::SendError(queued)) => {
                self.budget.release_held(&queued.held);
                Enqueued::Gone
            }
        }
    }
}

impl Outbox {
    /// Writes this socket's data frames as binary messages: its peer asked
    /// for them with `binary=1` on its `/relay` URL (ADR-211). They are then
    /// charged at their binary size, not their base64 JSON size.
    pub fn with_binary_data(mut self, binary: bool) -> Self {
        self.binary_data = binary;
        self.budget.binary_data.store(binary, Ordering::Relaxed);
        self
    }

    /// Whether this socket's data frames are written as binary messages.
    pub fn binary_data(&self) -> bool {
        self.binary_data
    }

    /// The next event to write: control first, then the ordered lane.
    ///
    /// `None` as soon as every sender is gone or the hub let the socket go
    /// ([`PeerSender::release`]), even with events still waiting: such a
    /// socket has nothing left to say. Cancel-safe.
    pub async fn recv(&mut self) -> Option<RelayServerEvent> {
        // Registered before the check, so a release in between still wakes us.
        let gone = self.budget.gone.notified();
        tokio::pin!(gone);
        gone.as_mut().enable();
        if self.is_closed() {
            return None;
        }
        tokio::select! {
            biased;
            () = gone => None,
            Some(event) = self.control.recv() => Some(event),
            Some(queued) = self.ordered.recv() => Some(self.take(queued)),
            else => None,
        }
    }

    /// The next event if one is waiting, even after every sender is gone.
    pub fn try_recv(&mut self) -> Result<RelayServerEvent, mpsc::error::TryRecvError> {
        if let Ok(event) = self.control.try_recv() {
            return Ok(event);
        }
        self.ordered.try_recv().map(|queued| self.take(queued))
    }

    fn take(&self, queued: Queued) -> RelayServerEvent {
        self.budget.release_held(&queued.held);
        queued.event
    }

    /// Whether every sender is gone or the hub let the socket go.
    pub fn is_closed(&self) -> bool {
        self.control.is_closed() || self.budget.is_closed()
    }

    /// This socket's budget.
    pub fn budget(&self) -> &Arc<SendBudget> {
        &self.budget
    }
}

impl Drop for Outbox {
    fn drop(&mut self) {
        // A guest exchange waiting for room learns at once that there will
        // never be any.
        self.budget.close();
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn data(conn_id: &str, bytes: usize) -> RelayServerEvent {
        RelayServerEvent::Frame {
            frame: RelayFrame::data(conn_id, vec![0; bytes]),
        }
    }

    fn open(conn_id: &str) -> RelayServerEvent {
        RelayServerEvent::Frame {
            frame: RelayFrame::open(conn_id, "m"),
        }
    }

    fn close(conn_id: &str) -> RelayServerEvent {
        RelayServerEvent::Frame {
            frame: RelayFrame::close(conn_id),
        }
    }

    fn conn_of(event: &RelayServerEvent) -> &str {
        match event {
            RelayServerEvent::Frame { frame } => &frame.conn_id,
            RelayServerEvent::Error { conn_id, .. } => conn_id.as_deref().unwrap_or(""),
            _ => "",
        }
    }

    #[test]
    fn every_payload_bearing_frame_is_charged() {
        for kind in [
            RelayFrameKind::Data,
            RelayFrameKind::GuestHttp,
            RelayFrameKind::GuestHttpChunk,
            RelayFrameKind::Ping,
        ] {
            let event = RelayServerEvent::Frame {
                frame: RelayFrame {
                    conn_id: "c".into(),
                    kind,
                    payload: vec![0; 3000],
                },
            };
            assert_eq!(
                lane_of(&event),
                Lane::Data {
                    cost: 4000 + 1 + 64
                },
                "{kind:?} is uncharged"
            );
        }
        assert_eq!(lane_of(&close("c")), Lane::Close);
        assert_eq!(lane_of(&open("c")), Lane::Open);
    }

    #[test]
    fn a_binary_socket_charges_a_data_frame_its_binary_size() {
        let frame = RelayFrame::data("c9", vec![0; 3000]);
        assert_eq!(frame_cost_on(&frame, false), frame_cost(&frame));
        assert_eq!(frame_cost_on(&frame, true), 3000 + 2 + 2);
        assert_eq!(
            frame_cost_on(&frame, true),
            frame.encode_binary().expect("binary").len(),
            "exactly what the socket writes"
        );
        // Frames that still go as JSON on a binary socket cost as before.
        let ping = RelayFrame {
            conn_id: "c9".into(),
            kind: RelayFrameKind::Ping,
            payload: vec![0; 3000],
        };
        assert_eq!(frame_cost_on(&ping, true), frame_cost(&ping));

        // Each queue charges the size it writes.
        let (json, _json_rx) = outbox(MIN_QUEUE_BYTES, 8);
        let (binary, binary_rx) = outbox(MIN_QUEUE_BYTES, 8);
        let _binary_rx = binary_rx.with_binary_data(true);
        assert_eq!(json.try_send(data("c9", 3000)), Enqueued::Queued);
        assert_eq!(binary.try_send(data("c9", 3000)), Enqueued::Queued);
        assert_eq!(json.budget().queued(), frame_cost(&frame));
        assert_eq!(binary.budget().queued(), 3000 + 2 + 2);
        assert!(json.try_send_data(frame.clone()).is_ok());
        assert!(binary.try_send_data(frame.clone()).is_ok());
        assert_eq!(binary.budget().queued(), 2 * (3000 + 2 + 2));
    }

    #[test]
    fn a_drained_queue_takes_the_next_frame_at_once() {
        // The full/not-full answer comes from the same counts the reader
        // releases into, so a queue that drained is never left "full".
        let (tx, mut rx) = outbox(MIN_QUEUE_BYTES, 2);
        assert_eq!(tx.try_send(data("a", 10)), Enqueued::Queued);
        assert_eq!(tx.try_send(data("b", 10)), Enqueued::Queued);
        assert_eq!(tx.try_send(data("c", 10)), Enqueued::Dropped);
        rx.try_recv().unwrap();
        rx.try_recv().unwrap();
        assert_eq!(tx.budget().queued(), 0);
        assert_eq!(tx.budget().queued_events(), 0);
        assert_eq!(tx.try_send(data("d", 10)), Enqueued::Queued);
    }

    #[test]
    fn a_budget_always_takes_one_frame_and_bounds_the_rest() {
        let budget = SendBudget::new(0, 100);
        assert_eq!(budget.capacity(), MIN_QUEUE_BYTES, "the floor applies");
        assert!(budget.try_charge(MIN_QUEUE_BYTES * 3));
        assert!(!budget.try_charge(1));
        budget.release(MIN_QUEUE_BYTES * 3);
        assert!(budget.try_charge(MIN_QUEUE_BYTES / 2));
        assert!(budget.try_charge(MIN_QUEUE_BYTES / 2));
        assert!(!budget.try_charge(1));
        budget.release(usize::MAX);
        budget.release(usize::MAX);
        budget.release(usize::MAX);
        assert_eq!(
            budget.queued(),
            0,
            "releasing more than charged never wraps"
        );
        assert_eq!(budget.queued_events(), 0);
    }

    #[test]
    fn control_and_closes_get_through_a_full_data_lane_in_the_right_order() {
        let (tx, mut rx) = outbox(MIN_QUEUE_BYTES, 1);
        assert_eq!(tx.try_send(data("s", 10)), Enqueued::Queued);
        assert_eq!(tx.try_send(data("s", 10)), Enqueued::Dropped);
        assert_eq!(tx.try_send(close("s")), Enqueued::Queued);
        let error = RelayServerEvent::Error {
            conn_id: Some("open".into()),
            error: rein_protocol::ConnectErrorBody::new("daemon_offline", "offline", None),
        };
        assert_eq!(tx.try_send(error), Enqueued::Queued);
        // Control first; the close stays behind the data queued before it.
        let order: Vec<String> = std::iter::from_fn(|| rx.try_recv().ok())
            .map(|event| match &event {
                RelayServerEvent::Frame { frame } => format!("{:?}:{}", frame.kind, frame.conn_id),
                other => format!("error:{}", conn_of(other)),
            })
            .collect();
        assert_eq!(order, ["error:open", "Data:s", "Close:s"]);
    }

    #[test]
    fn a_control_lane_that_overflows_flags_the_socket() {
        let (tx, _rx) = outbox(MIN_QUEUE_BYTES, 8);
        let overloaded = tx.overloaded();
        let presence = || RelayServerEvent::Presence {
            presence: rein_protocol::PresenceUpdate {
                machine_id: "m".into(),
                online: true,
                last_seen: None,
                last_seen_at: None,
                online_since: None,
            },
        };
        for _ in 0..CONTROL_QUEUE_DEPTH {
            assert_eq!(tx.try_send(presence()), Enqueued::Queued);
        }
        assert_eq!(tx.try_send(presence()), Enqueued::Dropped);
        // The flag keeps its permit for the socket task to see later.
        let flagged = overloaded.notified();
        tokio::pin!(flagged);
        assert!(
            futures::FutureExt::now_or_never(flagged).is_some(),
            "an overflowing socket was not flagged"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_reservation_waits_until_its_deadline_and_gives_back_unused_room() {
        let (tx, mut rx) = outbox(MIN_QUEUE_BYTES, 1);
        assert_eq!(tx.try_send(data("a", 10)), Enqueued::Queued);
        let started = Instant::now();
        let deadline = started + std::time::Duration::from_secs(2);
        assert_eq!(
            tx.reserve_until(&data("b", 10), deadline)
                .await
                .unwrap_err(),
            Enqueued::Dropped
        );
        assert_eq!(started.elapsed(), std::time::Duration::from_secs(2));
        rx.try_recv().unwrap();
        let held = tx
            .reserve_until(&data("b", 10), Instant::now())
            .await
            .expect("room after the drain");
        assert_eq!(tx.budget().queued_events(), 1);
        drop(held);
        assert_eq!(tx.budget().queued_events(), 0, "unused room was kept");
    }

    #[tokio::test]
    async fn a_released_socket_ends_without_draining_its_backlog() {
        let (tx, mut rx) = outbox(MIN_QUEUE_BYTES, 64);
        for n in 0..10 {
            tx.try_send(data("s", n));
        }
        drop(tx);
        assert!(rx.is_closed());
        assert!(
            rx.recv().await.is_none(),
            "a released socket drained its backlog"
        );
    }

    fn drain(rx: &mut Outbox) -> Vec<String> {
        std::iter::from_fn(|| rx.try_recv().ok())
            .map(|event| match &event {
                RelayServerEvent::Frame { frame } if frame.kind == RelayFrameKind::Open => {
                    format!("Open:{}", frame.conn_id)
                }
                RelayServerEvent::Frame { frame } => {
                    format!("{:?}:{}:{}", frame.kind, frame.conn_id, frame.payload.len())
                }
                other => format!("{other:?}"),
            })
            .collect()
    }

    #[test]
    fn closes_carry_nothing_coalesce_and_have_a_bounded_reserve() {
        let (tx, mut rx) = outbox(MIN_QUEUE_BYTES, 8);
        let overloaded = tx.overloaded();
        let padded = RelayServerEvent::Frame {
            frame: RelayFrame {
                conn_id: "s".into(),
                kind: RelayFrameKind::Close,
                payload: vec![9; 4096],
            },
        };
        assert_eq!(tx.try_send(padded), Enqueued::Queued);
        assert_eq!(
            tx.try_send(close("s")),
            Enqueued::Queued,
            "a repeat close is fine"
        );
        assert_eq!(
            tx.budget().queued_lifecycle(),
            1,
            "the repeat was coalesced"
        );
        assert_eq!(
            drain(&mut rx),
            ["Close:s:0"],
            "the forwarded close still carried the peer's payload"
        );
        assert_eq!(tx.budget().queued_lifecycle(), 0);

        for n in 0..LIFECYCLE_QUEUE_DEPTH {
            assert_eq!(tx.try_send(close(&n.to_string())), Enqueued::Queued);
        }
        assert!(futures::FutureExt::now_or_never(overloaded.notified()).is_none());
        assert_eq!(tx.try_send(close("one-too-many")), Enqueued::Dropped);
        assert!(
            futures::FutureExt::now_or_never(overloaded.notified()).is_some(),
            "a socket that let its closes pile up was not flagged"
        );
    }

    #[test]
    fn an_open_past_its_allowance_is_refused_and_the_socket_stays_up() {
        let (tx, mut rx) = outbox(MIN_QUEUE_BYTES, 8);
        let overloaded = tx.overloaded();
        for n in 0..OPEN_ALLOWANCE {
            assert_eq!(tx.try_send(open(&n.to_string())), Enqueued::Queued);
        }
        assert_eq!(tx.try_send(open("late")), Enqueued::Dropped);
        assert!(
            futures::FutureExt::now_or_never(overloaded.notified()).is_none(),
            "a refused open flagged the whole socket"
        );
        rx.try_recv().unwrap();
        assert_eq!(tx.try_send(open("late")), Enqueued::Queued);
    }

    #[test]
    fn a_reused_conn_id_arrives_close_then_open() {
        let (tx, mut rx) = outbox(MIN_QUEUE_BYTES, 8);
        tx.try_send(data("s", 3));
        tx.try_send(close("s"));
        tx.try_send(open("s"));
        tx.try_send(data("s", 5));
        assert_eq!(
            drain(&mut rx),
            ["Data:s:3", "Close:s:0", "Open:s", "Data:s:5"]
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_waiter_learns_at_once_that_the_socket_closed() {
        let (tx, rx) = outbox(MIN_QUEUE_BYTES, 1);
        tx.try_send(data("a", 10));
        let waiting = {
            let tx = tx.clone();
            tokio::spawn(async move {
                let started = Instant::now();
                let outcome = tx
                    .reserve_until(&data("b", 10), started + std::time::Duration::from_secs(30))
                    .await
                    .map(|_| ());
                (outcome, started.elapsed())
            })
        };
        while tx.budget().waiting() == 0 {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(std::time::Duration::from_secs(1)).await;
        drop(rx);
        let (outcome, waited) = waiting.await.unwrap();
        assert_eq!(outcome.unwrap_err(), Enqueued::Gone);
        assert_eq!(waited, std::time::Duration::from_secs(1));
    }

    #[test]
    fn open_close_open_close_on_one_conn_id_all_arrive_in_order() {
        let (tx, mut rx) = outbox(MIN_QUEUE_BYTES, 8);
        tx.try_send(open("s"));
        tx.try_send(close("s"));
        // A repeat close of the same session still merges.
        tx.try_send(close("s"));
        tx.try_send(open("s"));
        tx.try_send(close("s"));
        assert_eq!(
            drain(&mut rx),
            ["Open:s", "Close:s:0", "Open:s", "Close:s:0"],
            "the second session's close was merged into the first's"
        );
        assert_eq!(tx.budget().queued_lifecycle(), 0);
        assert_eq!(tx.budget().queued_lifecycle_bytes(), 0);
    }

    #[test]
    fn lifecycle_reserves_are_bounded_in_bytes_too() {
        let (tx, _rx) = outbox(MIN_QUEUE_BYTES, 8);
        let overloaded = tx.overloaded();
        let long = |n: usize| format!("{n:0>4096}");
        let mut queued = 0;
        while tx.try_send(close(&long(queued))) == Enqueued::Queued {
            queued += 1;
            assert!(
                queued < LIFECYCLE_QUEUE_DEPTH,
                "the byte bound never applied"
            );
        }
        assert!(tx.budget().queued_lifecycle_bytes() <= LIFECYCLE_QUEUE_BYTES);
        assert!(futures::FutureExt::now_or_never(overloaded.notified()).is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_cancelled_waiter_is_no_longer_counted() {
        let (tx, _rx) = outbox(MIN_QUEUE_BYTES, 1);
        tx.try_send(data("a", 10));
        let waiter = {
            let tx = tx.clone();
            tokio::spawn(async move {
                let _ = tx
                    .reserve_until(
                        &data("b", 10),
                        Instant::now() + std::time::Duration::from_secs(30),
                    )
                    .await;
            })
        };
        while tx.budget().waiting() == 0 {
            tokio::task::yield_now().await;
        }
        waiter.abort();
        let _ = waiter.await;
        assert_eq!(
            tx.budget().waiting(),
            0,
            "a cancelled waiter stayed counted"
        );
    }

    #[tokio::test]
    async fn a_released_socket_ends_its_writer_and_refuses_new_events_while_clones_live() {
        let (tx, mut rx) = outbox(MIN_QUEUE_BYTES, 8);
        let clone = tx.clone();
        tx.try_send(data("s", 4));
        tx.release();
        assert!(rx.recv().await.is_none(), "a released socket kept writing");
        assert_eq!(clone.try_send(data("s", 4)), Enqueued::Gone);
        assert!(clone.is_closed());
    }
}
