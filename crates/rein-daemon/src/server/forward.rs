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
    /// Wait for room. What is missed meanwhile is up to the [`LagPolicy`]; a
    /// client that stopped reading is the writer's to disconnect.
    Wait,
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
    /// Held for writing while an answer that says what these frames change
    /// is on its way ([`Connection::answer_gate`]).
    pub(super) answer_gate: Arc<tokio::sync::RwLock<()>>,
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
            answer_gate: Arc::clone(&conn.answer_gate),
            #[cfg(test)]
            backlog_taken: None,
        }
    }
}

/// One mapped frame plus, for the durable journal, the sequence to remember.
pub(super) struct ForwardFrame {
    pub(super) permission: Option<super::Permission>,
    /// Frame sent to the client.
    pub(super) frame: ServerFrame,
    /// New durable sequence this connection has reached, if any.
    pub(super) advance_to: Option<u64>,
    /// A watermark (ADR-114): queued at most once per
    /// [`super::thread_watch::WATERMARK_EVERY`], and otherwise dropped
    /// without moving the cursor.
    pub(super) watermark: bool,
}

impl ForwardFrame {
    /// A journal event that advances the client's resume cursor.
    pub(super) fn durable(frame: ServerFrame, seq: u64) -> Self {
        Self {
            frame,
            permission: None,
            advance_to: Some(seq),
            watermark: false,
        }
    }

    /// A watermark standing in for a journal event the connection left out
    /// (ADR-114).
    pub(super) fn watermark(seq: u64) -> Self {
        Self {
            frame: ServerFrame::Watermark { seq },
            permission: None,
            advance_to: Some(seq),
            watermark: true,
        }
    }

    /// A transient frame that carries the current durable sequence unchanged.
    pub(super) fn transient(frame: ServerFrame) -> Self {
        Self {
            frame,
            permission: None,
            advance_to: None,
            watermark: false,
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
    permission: Option<super::Permission>,
    text: String,
    /// The durable sequence it carries, if any.
    advance_to: Option<u64>,
    /// Whether it is a rate-limited watermark.
    watermark: bool,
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
    let mut watermarks = WatermarkPace::default();
    loop {
        // Held frames go first, in order, as soon as no replay owns the wire.
        if !backlog.is_empty()
            && let Ok(_gate) = context.replay_gate.try_read()
        {
            while let Some(prepared) = backlog.pop_front() {
                if let Step::Stop = deliver(prepared, &context, &config, &mut watermarks).await {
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
            // Behind an answer being written, never ahead of it: the client
            // would take the older state in that answer for the news.
            let _answered = context.answer_gate.read().await;
            if accepts(&context, &config)
                && let Some(prepared) = prepare(item, &context, &map)
                && let Step::Stop = deliver(prepared, &context, &config, &mut watermarks).await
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
                    && let Step::Stop = deliver(prepared, &context, &config, &mut watermarks).await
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
    // There is one writer. Keep the wake if it is between select calls.
    context.overflowed.store(true, Ordering::Release);
    context.notify.notify_one();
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
        permission: forwarded.permission,
        advance_to: forwarded.advance_to,
        watermark: forwarded.watermark,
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

/// When this forwarder last queued a watermark (ADR-114).
#[derive(Debug, Default)]
struct WatermarkPace {
    last: Option<std::time::Instant>,
}

impl WatermarkPace {
    /// Whether a watermark may be queued at `now`.
    fn due(&self, now: std::time::Instant) -> bool {
        self.last
            .is_none_or(|at| now.duration_since(at) >= super::thread_watch::WATERMARK_EVERY)
    }
}

/// Filters and queues one prepared frame.
async fn deliver(
    prepared: Prepared,
    context: &ForwardContext,
    config: &ForwardConfig,
    watermarks: &mut WatermarkPace,
) -> Step {
    if !accepts(context, config) {
        return Step::Continue;
    }
    let now = std::time::Instant::now();
    if let Some(seq) = prepared.advance_to {
        // The replay (or an earlier frame) already carried this row.
        if seq <= context.last_seq.load(Ordering::Relaxed) {
            return Step::Continue;
        }
        // Too soon after the last watermark that went out: this one is
        // dropped, and the cursor stays where the client has it. The window
        // is timed from watermarks queued here, so one dropped above (or
        // never accepted) does not hold back the next.
        if prepared.watermark && !watermarks.due(now) {
            return Step::Continue;
        }
    }
    let queued = match context
        .tx
        .try_send(Outbound::Text(prepared.text).guarded(prepared.permission))
    {
        Ok(()) => Step::Continue,
        Err(mpsc::error::TrySendError::Full(message)) => match config.full {
            FullPolicy::Disconnect => {
                tracing::warn!("client outbound queue is full; dropping the connection");
                overflow(context);
                Step::Stop
            }
            FullPolicy::Wait => match context.tx.send(message).await {
                Ok(()) => Step::Continue,
                Err(_) => Step::Stop,
            },
        },
        Err(mpsc::error::TrySendError::Closed(_)) => Step::Stop,
    };
    if matches!(queued, Step::Continue) {
        if let Some(seq) = prepared.advance_to {
            context.last_seq.fetch_max(seq, Ordering::Relaxed);
        }
        if prepared.watermark {
            watermarks.last = Some(now);
        }
    }
    queued
}

#[cfg(test)]
mod tests {
    use super::*;

    fn context(tx: mpsc::Sender<Outbound>, last_seq: u64) -> ForwardContext {
        ForwardContext {
            tx,
            topics: Arc::new(RwLock::new(vec![Topic::All])),
            ready: Arc::new(AtomicBool::new(true)),
            overflowed: Arc::new(AtomicBool::new(false)),
            notify: Arc::new(Notify::new()),
            last_seq: Arc::new(AtomicU64::new(last_seq)),
            replay_gate: Arc::default(),
            answer_gate: Arc::default(),
            backlog_taken: None,
        }
    }

    fn prepared(forwarded: ForwardFrame) -> Prepared {
        Prepared {
            text: serde_json::to_string(&forwarded.frame).unwrap(),
            permission: forwarded.permission,
            advance_to: forwarded.advance_to,
            watermark: forwarded.watermark,
        }
    }

    fn queued(rx: &mut mpsc::Receiver<Outbound>) -> usize {
        let mut count = 0;
        while rx.try_recv().is_ok() {
            count += 1;
        }
        count
    }

    #[tokio::test]
    async fn overflow_wakes_a_late_writer_without_advancing_the_cursor() {
        let (tx, _rx) = mpsc::channel(1);
        tx.send(Outbound::Text("queued".into())).await.unwrap();
        let context = context(tx, 10);
        let step = deliver(
            prepared(ForwardFrame::watermark(11)),
            &context,
            &ForwardConfig::JOURNAL,
            &mut WatermarkPace::default(),
        )
        .await;
        assert!(matches!(step, Step::Stop));
        assert_eq!(context.last_seq.load(Ordering::Relaxed), 10);
        assert!(futures::FutureExt::now_or_never(context.notify.notified()).is_some());
    }

    /// ADR-114: the watermark window is timed from a watermark that went out.
    /// One dropped because the replay already passed its sequence must not
    /// hold back the next for 250 ms.
    #[tokio::test]
    async fn a_dropped_watermark_does_not_start_the_window() {
        let (tx, mut rx) = mpsc::channel(8);
        let context = context(tx, 10);
        let mut pace = WatermarkPace::default();
        let config = ForwardConfig::JOURNAL;

        // At or below the cursor: dropped, and not counted as sent.
        deliver(
            prepared(ForwardFrame::watermark(9)),
            &context,
            &config,
            &mut pace,
        )
        .await;
        assert_eq!(queued(&mut rx), 0);
        assert!(pace.last.is_none());

        // So the next one goes out at once and moves the cursor.
        deliver(
            prepared(ForwardFrame::watermark(11)),
            &context,
            &config,
            &mut pace,
        )
        .await;
        assert_eq!(queued(&mut rx), 1);
        assert_eq!(context.last_seq.load(Ordering::Relaxed), 11);

        // A third inside the window is dropped and leaves the cursor alone,
        // while a followed event still goes out.
        deliver(
            prepared(ForwardFrame::watermark(12)),
            &context,
            &config,
            &mut pace,
        )
        .await;
        assert_eq!(queued(&mut rx), 0);
        assert_eq!(context.last_seq.load(Ordering::Relaxed), 11);
        let event = ForwardFrame::durable(
            ServerFrame::Event {
                seq: 13,
                event: rein_protocol::Event::HostsChanged {
                    hosts: Vec::new(),
                    computer_name: None,
                },
            },
            13,
        );
        deliver(prepared(event), &context, &config, &mut pace).await;
        assert_eq!(queued(&mut rx), 1);
        assert_eq!(context.last_seq.load(Ordering::Relaxed), 13);
    }

    /// A long replay fills the queue. A notice that comes meanwhile waits for
    /// room, and the ones after it still go out.
    #[tokio::test]
    async fn a_notice_waits_for_room_in_a_full_queue() {
        let (tx, mut rx) = mpsc::channel(1);
        tx.send(Outbound::Text("replayed".into())).await.unwrap();
        let (sender, subscription) = broadcast::channel(8);
        let config = ForwardConfig {
            label: "test switch",
            topic: Some(Topic::Threads),
            lag: LagPolicy::Skip,
            full: FullPolicy::Wait,
            after_replay: false,
        };
        let forwarder = tokio::spawn(forward_loop(
            subscription,
            context(tx, 0),
            config,
            |enabled: bool, _last| {
                Some(ForwardFrame::transient(ServerFrame::ThreadGroupsChanged {
                    enabled,
                }))
            },
        ));
        sender.send(true).unwrap();
        // The forwarder takes it and finds the queue full.
        while !sender.is_empty() {
            tokio::task::yield_now().await;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
        let mut texts = Vec::new();
        for next in [None, Some(false), None] {
            if let Some(enabled) = next {
                sender.send(enabled).unwrap();
            }
            let received = tokio::time::timeout(std::time::Duration::from_secs(5), rx.recv());
            let Ok(Some(Outbound::Text(text))) = received.await else {
                panic!("a notice was lost after {texts:?}");
            };
            texts.push(text);
        }
        assert!(texts[1].contains("true"), "{texts:?}");
        assert!(texts[2].contains("false"), "{texts:?}");
        forwarder.abort();
    }
}
