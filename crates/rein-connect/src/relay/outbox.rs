//! One relay socket's outbound queues (ADR-089).
//!
//! Every socket has exactly one writer task, and everything the relay sends it
//! goes through one [`PeerSender`] into one [`Outbox`]. Nothing that enqueues
//! ever waits on a shared loop: a frame either fits now or is dropped, so one
//! slow socket cannot hold up the socket that sends to it, or that socket's
//! other sessions.
//!
//! There are two lanes:
//!
//! - **Control** carries out-of-band events: errors, opens, presence,
//!   snapshots and pairing notices. It has its own small bound, so a socket
//!   whose data is backed up still hears about a refused open. A socket that
//!   lets even this lane fill is not reading at all; it is flagged
//!   [`PeerSender::overloaded`] and its socket task drops it.
//! - **Data** carries payload-bearing frames in order: session data, guest
//!   requests and chunks, and ping echoes. Each is charged against a byte
//!   budget and an event cap; one that does not fit is dropped (the Noise
//!   session layer retransmits session data). A `close` and a guest `cancel`
//!   ride this lane too, so they arrive after the data queued before them,
//!   but they are never charged and never dropped.
//!
//! The writer takes control events first. Budget is given back when an event
//! leaves the queue, so the accounting covers what is waiting, not the one
//! message being written.

use std::sync::{Arc, Mutex};

use rein_protocol::{RelayFrame, RelayFrameKind, RelayServerEvent};
use tokio::sync::{Notify, mpsc};
use tokio::time::Instant;

/// How many control events one socket may have waiting.
pub const CONTROL_QUEUE_DEPTH: usize = 256;

/// The smallest per-socket byte budget the relay accepts, whatever the
/// configuration says.
pub const MIN_QUEUE_BYTES: usize = 64 * 1024;

/// What one data-lane frame costs a socket's budget: roughly its size on the
/// wire (base64 payload in JSON).
pub fn frame_cost(frame: &RelayFrame) -> usize {
    frame.payload.len().div_ceil(3) * 4 + frame.conn_id.len() + 64
}

/// Which lane an event travels in.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Lane {
    /// Out of band, bounded by [`CONTROL_QUEUE_DEPTH`].
    Control,
    /// In order, charged against the budget; dropped when it does not fit.
    Data {
        /// Bytes charged.
        cost: usize,
    },
    /// In order behind data, never charged and never dropped.
    Ordered,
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
            RelayFrameKind::Close | RelayFrameKind::GuestHttpCancel => Lane::Ordered,
            RelayFrameKind::Open
            | RelayFrameKind::Activity
            | RelayFrameKind::GuestHttpAdmit
            | RelayFrameKind::Hello => Lane::Control,
        },
        _ => Lane::Control,
    }
}

/// What became of one event handed to a [`PeerSender`].
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Enqueued {
    /// Waiting for the writer.
    Queued,
    /// It did not fit and was dropped. For the control lane this also flags
    /// the socket as overloaded.
    Dropped,
    /// The socket is gone.
    Gone,
}

/// The bytes and events one socket's data lane may hold.
///
/// One lock covers both counts and every check-and-charge, so "full" is
/// always read from the same state the writer releases into: a queue that
/// drained is never reported full afterwards.
#[derive(Debug)]
pub struct SendBudget {
    bytes_cap: usize,
    events_cap: usize,
    used: Mutex<Used>,
    freed: Notify,
}

#[derive(Debug, Default)]
struct Used {
    bytes: usize,
    events: usize,
}

impl SendBudget {
    /// A budget of `bytes` (at least [`MIN_QUEUE_BYTES`]) and `events` (at
    /// least one).
    pub fn new(bytes: usize, events: usize) -> Arc<Self> {
        Arc::new(Self {
            bytes_cap: bytes.max(MIN_QUEUE_BYTES),
            events_cap: events.max(1),
            used: Mutex::default(),
            freed: Notify::new(),
        })
    }

    fn used(&self) -> std::sync::MutexGuard<'_, Used> {
        self.used
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
    }

    /// The byte capacity.
    pub fn capacity(&self) -> usize {
        self.bytes_cap
    }

    /// Bytes waiting right now.
    pub fn queued(&self) -> usize {
        self.used().bytes
    }

    /// Events waiting right now.
    pub fn queued_events(&self) -> usize {
        self.used().events
    }

    /// Charges `cost` if it fits now. An empty queue always takes one event,
    /// however large, so a frame the size limit allows can always be sent.
    pub fn try_charge(&self, cost: usize) -> bool {
        let mut used = self.used();
        if used.events >= self.events_cap
            || (used.bytes != 0 && used.bytes.saturating_add(cost) > self.bytes_cap)
        {
            return false;
        }
        used.bytes = used.bytes.saturating_add(cost);
        used.events += 1;
        true
    }

    /// Charges `cost`, waiting until `deadline` for room. Only callers that
    /// own their task (an HTTP request) may wait; a socket's read loop never
    /// does.
    pub async fn charge_until(&self, cost: usize, deadline: Instant) -> bool {
        loop {
            // Registered before the check, so a release between the check and
            // the wait still wakes this waiter.
            let freed = self.freed.notified();
            tokio::pin!(freed);
            freed.as_mut().enable();
            if self.try_charge(cost) {
                return true;
            }
            if tokio::time::timeout_at(deadline, freed).await.is_err() {
                return self.try_charge(cost);
            }
        }
    }

    /// Gives back one charged event.
    pub fn release(&self, cost: usize) {
        {
            let mut used = self.used();
            used.bytes = used.bytes.saturating_sub(cost);
            used.events = used.events.saturating_sub(1);
        }
        self.freed.notify_waiters();
    }
}

/// One data-lane entry.
#[derive(Debug)]
struct Queued {
    event: RelayServerEvent,
    /// Bytes charged, or `None` for an ordered event that was not.
    charged: Option<usize>,
}

/// The sending side of one socket. Cloning it is cheap; dropping the hub's
/// last clone closes the socket.
#[derive(Clone, Debug)]
pub struct PeerSender {
    control: mpsc::Sender<RelayServerEvent>,
    data: mpsc::UnboundedSender<Queued>,
    budget: Arc<SendBudget>,
    overloaded: Arc<Notify>,
}

/// The receiving side of one socket, read only by its writer (and by tests).
#[derive(Debug)]
pub struct Outbox {
    control: mpsc::Receiver<RelayServerEvent>,
    data: mpsc::UnboundedReceiver<Queued>,
    budget: Arc<SendBudget>,
}

/// A new socket's queues: a byte budget of `bytes` and at most `events` data
/// events waiting.
pub fn outbox(bytes: usize, events: usize) -> (PeerSender, Outbox) {
    let (control_tx, control_rx) = mpsc::channel(CONTROL_QUEUE_DEPTH);
    let (data_tx, data_rx) = mpsc::unbounded_channel();
    let budget = SendBudget::new(bytes, events);
    (
        PeerSender {
            control: control_tx,
            data: data_tx,
            budget: Arc::clone(&budget),
            overloaded: Arc::new(Notify::new()),
        },
        Outbox {
            control: control_rx,
            data: data_rx,
            budget,
        },
    )
}

/// Room held in a socket's data lane for one event.
///
/// Dropping it unused gives the room back; [`Reservation::send`] queues the
/// event without another await, so a caller can check something in between
/// and still commit atomically.
#[derive(Debug)]
pub struct Reservation<'a> {
    sender: &'a PeerSender,
    lane: Lane,
    sent: bool,
}

impl Reservation<'_> {
    /// Queues the event the room was held for.
    pub fn send(mut self, event: RelayServerEvent) -> Enqueued {
        self.sent = true;
        self.sender.commit(event, self.lane)
    }
}

impl Drop for Reservation<'_> {
    fn drop(&mut self) {
        if !self.sent
            && let Lane::Data { cost } = self.lane
        {
            self.sender.budget.release(cost);
        }
    }
}

impl PeerSender {
    /// Whether the socket's writer is gone.
    pub fn is_closed(&self) -> bool {
        self.control.is_closed()
    }

    /// This socket's data budget.
    pub fn budget(&self) -> &Arc<SendBudget> {
        &self.budget
    }

    /// Fires once the control lane overflowed: the socket is not reading.
    pub fn overloaded(&self) -> Arc<Notify> {
        Arc::clone(&self.overloaded)
    }

    /// Queues an event now or not at all. Never waits.
    pub fn try_send(&self, event: RelayServerEvent) -> Enqueued {
        let lane = lane_of(&event);
        match lane {
            Lane::Control => match self.control.try_send(event) {
                Ok(()) => Enqueued::Queued,
                Err(mpsc::error::TrySendError::Full(_)) => {
                    self.overloaded.notify_one();
                    Enqueued::Dropped
                }
                Err(mpsc::error::TrySendError::Closed(_)) => Enqueued::Gone,
            },
            Lane::Data { cost } => {
                if self.is_closed() {
                    return Enqueued::Gone;
                }
                if !self.budget.try_charge(cost) {
                    return Enqueued::Dropped;
                }
                self.commit(event, lane)
            }
            Lane::Ordered => self.commit(event, lane),
        }
    }

    /// Holds room for `event`'s lane, waiting until `deadline` for data-lane
    /// room. Control and ordered events need no room and never wait.
    pub async fn reserve_until(
        &self,
        event: &RelayServerEvent,
        deadline: Instant,
    ) -> Option<Reservation<'_>> {
        let lane = lane_of(event);
        if let Lane::Data { cost } = lane
            && !self.budget.charge_until(cost, deadline).await
        {
            return None;
        }
        Some(Reservation {
            sender: self,
            lane,
            sent: false,
        })
    }

    /// Queues an event whose room is already held.
    fn commit(&self, event: RelayServerEvent, lane: Lane) -> Enqueued {
        let result = match lane {
            Lane::Control => return self.try_send(event),
            Lane::Data { cost } => self.data.send(Queued {
                event,
                charged: Some(cost),
            }),
            Lane::Ordered => self.data.send(Queued {
                event,
                charged: None,
            }),
        };
        match result {
            Ok(()) => Enqueued::Queued,
            Err(_) => {
                if let Lane::Data { cost } = lane {
                    self.budget.release(cost);
                }
                Enqueued::Gone
            }
        }
    }
}

impl Outbox {
    /// The next event to write: control first, then data in order. `None`
    /// once every sender is gone and both lanes are empty. Cancel-safe.
    pub async fn recv(&mut self) -> Option<RelayServerEvent> {
        tokio::select! {
            biased;
            Some(event) = self.control.recv() => Some(event),
            Some(queued) = self.data.recv() => Some(self.take(queued)),
            else => None,
        }
    }

    /// The next event if one is waiting.
    pub fn try_recv(&mut self) -> Result<RelayServerEvent, mpsc::error::TryRecvError> {
        match self.control.try_recv() {
            Ok(event) => return Ok(event),
            Err(mpsc::error::TryRecvError::Empty | mpsc::error::TryRecvError::Disconnected) => {}
        }
        self.data.try_recv().map(|queued| self.take(queued))
    }

    fn take(&self, queued: Queued) -> RelayServerEvent {
        if let Some(cost) = queued.charged {
            self.budget.release(cost);
        }
        queued.event
    }

    /// Whether every sender is gone.
    pub fn is_closed(&self) -> bool {
        self.control.is_closed()
    }

    /// This socket's data budget.
    pub fn budget(&self) -> &Arc<SendBudget> {
        &self.budget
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
        assert_eq!(lane_of(&close("c")), Lane::Ordered);
        assert_eq!(
            lane_of(&RelayServerEvent::Frame {
                frame: RelayFrame::open("c", "m")
            }),
            Lane::Control
        );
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
        assert!(tx.reserve_until(&data("b", 10), deadline).await.is_none());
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
    async fn the_outbox_ends_once_every_sender_is_gone_and_it_is_empty() {
        let (tx, mut rx) = outbox(MIN_QUEUE_BYTES, 8);
        tx.try_send(close("s"));
        drop(tx);
        assert!(rx.recv().await.is_some());
        assert!(rx.recv().await.is_none());
        assert!(rx.is_closed());
    }
}
