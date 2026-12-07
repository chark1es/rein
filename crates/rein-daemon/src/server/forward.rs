//! Generic transient-event forwarding.
//!
//! Every service subscribes to its own broadcast channel and pushes frames at
//! the client. The loops differ only in the event type, the topic filter, the
//! mapping into a [`ServerFrame`] and how they react to a lagged receiver or a
//! full outbound queue, so one [`forward_loop`] covers them all.

use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, RwLock};

use rein_protocol::{ServerFrame, Topic};
use tokio::sync::{Notify, broadcast, mpsc};

use super::{Connection, Outbound};

/// What a forwarder does when the broadcast receiver falls behind.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum LagPolicy {
    /// Report the overflow and drop the connection so the client resumes.
    Disconnect,
    /// Log the miss and keep forwarding newer events.
    Skip,
}

/// What a forwarder does when the client's outbound queue is full.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum FullPolicy {
    /// Report the overflow and drop the connection so the client resumes.
    Disconnect,
    /// Drop this event; another loop owns the disconnect.
    Drop,
}

/// Per-channel behavior for [`forward_loop`].
#[derive(Clone, Copy, Debug)]
pub(super) struct ForwardConfig {
    /// Human label used in lag warnings ("event broadcast", "skill broadcast").
    pub(super) label: &'static str,
    /// Topic a client must subscribe to, or `None` for always-forwarded frames.
    pub(super) topic: Option<Topic>,
    /// Reaction to a lagged receiver.
    pub(super) lag: LagPolicy,
    /// Reaction to a full outbound queue.
    pub(super) full: FullPolicy,
    /// Wait for a running subscribe replay before forwarding, so a live
    /// journal event never overtakes the history below it (ADR-094).
    pub(super) after_replay: bool,
}

impl ForwardConfig {
    /// A durable-thread-journal forwarder.
    pub(super) const JOURNAL: Self = Self {
        label: "event broadcast",
        topic: Some(Topic::Threads),
        lag: LagPolicy::Disconnect,
        full: FullPolicy::Disconnect,
        after_replay: true,
    };

    /// A forwarder with no topic gate and fail-closed overflow handling.
    pub(super) const fn always_on(label: &'static str) -> Self {
        Self {
            label,
            topic: None,
            lag: LagPolicy::Disconnect,
            full: FullPolicy::Disconnect,
            after_replay: false,
        }
    }
}

/// The per-connection plumbing every forwarder needs.
#[derive(Clone)]
pub(super) struct ForwardContext {
    /// This connection's outbound queue.
    pub(super) tx: mpsc::Sender<Outbound>,
    /// Topics the client subscribed to after `Hello`.
    pub(super) topics: Arc<RwLock<Vec<Topic>>>,
    /// False until the client completes `Hello`.
    pub(super) ready: Arc<AtomicBool>,
    /// Set when this connection must be dropped with a resume hint.
    pub(super) overflowed: Arc<AtomicBool>,
    /// Wakes the writer loop on overflow.
    pub(super) notify: Arc<Notify>,
    /// Highest durable sequence this connection has seen.
    pub(super) last_seq: Arc<AtomicU64>,
    /// Held for writing while a subscribe replay streams.
    pub(super) replay_gate: Arc<tokio::sync::RwLock<()>>,
    /// Gains a permit for every item taken into the replay backlog, so a
    /// test can wait for the forwarder without polling.
    #[cfg(test)]
    pub(super) backlog_taken: Option<Arc<tokio::sync::Semaphore>>,
}

impl ForwardContext {
    /// Snapshots the shared state of one connection.
    pub(super) fn for_connection(conn: &Connection) -> Self {
        Self {
            tx: conn.tx.clone(),
            topics: Arc::clone(&conn.topics),
            ready: Arc::clone(&conn.ready),
            overflowed: Arc::clone(&conn.overflowed),
            notify: Arc::clone(&conn.notify),
            last_seq: Arc::clone(&conn.last_seq),
            replay_gate: Arc::clone(&conn.replay_gate),
            #[cfg(test)]
            backlog_taken: None,
        }
    }
}

/// One mapped frame plus, for the durable journal, the sequence to remember.
pub(super) struct ForwardFrame {
    /// Frame sent to the client.
    pub(super) frame: ServerFrame,
    /// New durable sequence this connection has reached, if any.
    pub(super) advance_to: Option<u64>,
}

impl ForwardFrame {
    /// A journal event that advances the client's resume cursor.
    pub(super) fn durable(frame: ServerFrame, seq: u64) -> Self {
        Self {
            frame,
            advance_to: Some(seq),
        }
    }

    /// A transient frame that carries the current durable sequence unchanged.
    pub(super) fn transient(frame: ServerFrame) -> Self {
        Self {
            frame,
            advance_to: None,
        }
    }
}

/// How many journal items a forwarder holds while a subscribe replay owns
/// the wire (ADR-094). It keeps draining the broadcast meanwhile, so a long
/// replay never makes the receiver lag; only a backlog past this many items
/// drops the connection with a resume hint.
pub(super) const REPLAY_BACKLOG: usize = 4_096;

/// The most serialized frame text a forwarder holds behind a replay. Past it
/// (or past [`REPLAY_BACKLOG`] items) the connection drops with a resume hint.
pub(super) const REPLAY_BACKLOG_BYTES: usize = 8 * 1024 * 1024;

/// What one item did to the connection.
enum Step {
    /// Sent or skipped; keep going.
    Continue,
    /// The connection is done (closed, or dropped with a resume hint).
    Stop,
}

/// A frame mapped and serialized, waiting to be sent.
struct Prepared {
    text: String,
    /// The durable sequence it carries, if any.
    advance_to: Option<u64>,
}

/// Forwards one broadcast channel into a client's outbound queue.
///
/// `map` turns a channel item into a protocol frame. The current `last_seq` is
/// passed in so a transient frame can echo the durable cursor, and the closure
/// may capture service context such as the local host id. Returning `None`
/// drops the item, which services use for internal events the UI never sees.
///
/// A forwarder with `after_replay` never sends while a subscribe replay holds
/// the connection's replay gate: items received meanwhile are mapped and wait,
/// in order, in a backlog bounded by count and by bytes, and go out once the
/// gate opens. A durable row at or below the sequence the connection already
/// reached (the replay sent it) is skipped, so no row is sent twice and the
/// cursor never moves backward.
pub(super) async fn forward_loop<T, F>(
    mut subscription: broadcast::Receiver<T>,
    context: ForwardContext,
    config: ForwardConfig,
    map: F,
) where
    T: Clone + Send + 'static,
    F: Fn(T, &AtomicU64) -> Option<ForwardFrame> + Send + 'static,
{
    let mut backlog: std::collections::VecDeque<Prepared> = std::collections::VecDeque::new();
    let mut backlog_bytes = 0_usize;
    loop {
        // Held frames go first, in order, as soon as no replay owns the wire.
        if !backlog.is_empty()
            && let Ok(_gate) = context.replay_gate.try_read()
        {
            while let Some(prepared) = backlog.pop_front() {
                if let Step::Stop = deliver(prepared, &context, &config) {
                    return;
                }
            }
            backlog_bytes = 0;
            continue;
        }

        let received = if backlog.is_empty() {
            subscription.recv().await
        } else {
            tokio::select! {
                biased;
                // The gate opened: loop back and flush under it.
                _gate = context.replay_gate.read() => continue,
                received = subscription.recv() => received,
            }
        };
        let item = match received {
            Ok(item) => item,
            Err(broadcast::error::RecvError::Lagged(missed)) => match config.lag {
                LagPolicy::Disconnect => {
                    tracing::warn!(missed, "client fell behind the {}", config.label);
                    overflow(&context);
                    return;
                }
                LagPolicy::Skip => continue,
            },
            Err(broadcast::error::RecvError::Closed) => return,
        };

        if !config.after_replay {
            if accepts(&context, &config)
                && let Some(prepared) = prepare(item, &context, &map)
                && let Step::Stop = deliver(prepared, &context, &config)
            {
                return;
            }
            continue;
        }
        // The read side is held through the send, so a replay cannot start
        // between the checks in `deliver` and the queue.
        match context.replay_gate.try_read() {
            Ok(_gate) if backlog.is_empty() => {
                if accepts(&context, &config)
                    && let Some(prepared) = prepare(item, &context, &map)
                    && let Step::Stop = deliver(prepared, &context, &config)
                {
                    return;
                }
            }
            _ => {
                let Some(prepared) = prepare(item, &context, &map) else {
                    continue;
                };
                if backlog.len() >= REPLAY_BACKLOG
                    || backlog_bytes + prepared.text.len() > REPLAY_BACKLOG_BYTES
                {
                    tracing::warn!(
                        "client backlog behind a replay is full; dropping the connection"
                    );
                    overflow(&context);
                    return;
                }
                backlog_bytes += prepared.text.len();
                backlog.push_back(prepared);
                #[cfg(test)]
                if let Some(taken) = &context.backlog_taken {
                    taken.add_permits(1);
                }
            }
        }
    }
}

fn overflow(context: &ForwardContext) {
    context.overflowed.store(true, Ordering::Relaxed);
    context.notify.notify_waiters();
}

/// Maps and serializes one item; `None` drops it.
fn prepare<T, F>(item: T, context: &ForwardContext, map: &F) -> Option<Prepared>
where
    F: Fn(T, &AtomicU64) -> Option<ForwardFrame>,
{
    let forwarded = map(item, &context.last_seq)?;
    let text = serde_json::to_string(&forwarded.frame).ok()?;
    Some(Prepared {
        text,
        advance_to: forwarded.advance_to,
    })
}

/// Whether the connection takes this forwarder's frames now: it finished
/// `Hello` and subscribed to the topic.
fn accepts(context: &ForwardContext, config: &ForwardConfig) -> bool {
    if !context.ready.load(Ordering::Relaxed) {
        return false;
    }
    let Some(required) = config.topic else {
        return true;
    };
    let topics = context
        .topics
        .read()
        .unwrap_or_else(|poisoned| poisoned.into_inner());
    topics
        .iter()
        .any(|topic| matches!(topic, Topic::All) || *topic == required)
}

/// Filters and queues one prepared frame.
fn deliver(prepared: Prepared, context: &ForwardContext, config: &ForwardConfig) -> Step {
    if !accepts(context, config) {
        return Step::Continue;
    }
    if let Some(seq) = prepared.advance_to {
        // The replay (or an earlier frame) already carried this row.
        if seq <= context.last_seq.load(Ordering::Relaxed) {
            return Step::Continue;
        }
        context.last_seq.fetch_max(seq, Ordering::Relaxed);
    }
    match context.tx.try_send(Outbound::Text(prepared.text)) {
        Ok(()) => Step::Continue,
        Err(mpsc::error::TrySendError::Full(_)) => match config.full {
            FullPolicy::Disconnect => {
                tracing::warn!("client outbound queue is full; dropping the connection");
                overflow(context);
                Step::Stop
            }
            FullPolicy::Drop => Step::Stop,
        },
        Err(mpsc::error::TrySendError::Closed(_)) => Step::Stop,
    }
}
