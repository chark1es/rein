//! The OpenCode event stream: subscribe, follow, reconnect and catch up
//! (ADR-198).
//!
//! OpenCode's `GET /api/event` has no replay. An event sent while the stream
//! is down is gone: an execution's end, a permission request, reply text.
//! So the stream is followed like this:
//!
//! - The subscribe request must answer its headers within
//!   [`StreamTiming::headers`], and a stream silent for longer than
//!   [`StreamTiming::silence`] counts as stuck (OpenCode sends a heartbeat
//!   every 10–15 s). Either reconnects.
//! - A reconnect is quiet. Only a refused subscription (4xx) or
//!   [`StreamTiming::attempts`] failures in a row raise an error, once per
//!   outage; a dead server is reported by the supervisor, not here.
//! - After each resubscribe, the stream reconciles with OpenCode's state
//!   (t3code #39134): `GET /api/session/active`, the history's `idle` end of
//!   an open turn the session no longer runs, and each session's pending
//!   permissions, raising the ones never shown and withdrawing shown ones
//!   OpenCode no longer has. Subagent sessions are reconciled the same way.
//! - OpenCode going idle after a started execution whose end never arrived
//!   also reconciles, so a lost end settles from history instead of keeping
//!   the turn Working.
//!
//! A reconcile settles a turn only from a definite end in history. The reads
//! run beside the live stream, and what they find is applied under the same
//! locks, against the turn generation it was read for: a live end that wins
//! the race makes the reconcile's end a no-op.

use std::collections::HashSet;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, Weak};
use std::time::Duration;

use futures::StreamExt;
use reqwest::header::ACCEPT;
use serde_json::{Value, json};
use tokio::sync::{mpsc, oneshot};

use super::protocol::HistoryEnd;
use super::subagents::OpenCodeSubagentTracker;
use super::{DIAGNOSTIC_CHARS, OpenCodeParser, SseLines, lock, route_line, route_value, truncate};
use crate::HarnessEvent;

/// How many history messages one read looks at, newest first.
const HISTORY_PAGE: usize = 50;
/// How long one reconcile may take in all.
const RECONCILE_TIMEOUT: Duration = Duration::from_secs(15);
/// How long one reconcile HTTP read may take.
const READ_TIMEOUT: Duration = Duration::from_secs(5);
/// How many times an idle session's history is read for an end that may not
/// be saved yet.
const HISTORY_READS: usize = 3;

/// The stream's deadlines and retry pacing.
#[derive(Clone, Copy, Debug)]
pub(super) struct StreamTiming {
    /// The subscribe request's response headers (t3code #30201).
    pub(super) headers: Duration,
    /// Silence on an open stream before it counts as stuck.
    pub(super) silence: Duration,
    /// The first wait before a reconnect; it doubles after each failure.
    pub(super) retry: Duration,
    /// The longest wait between reconnects.
    pub(super) retry_max: Duration,
    /// Failed subscriptions in a row before the outage is reported.
    pub(super) attempts: u32,
    /// The wait before an idle-triggered reconcile, and between history
    /// reads, so a live end or a just-saved one can land first.
    pub(super) settle: Duration,
}

impl Default for StreamTiming {
    fn default() -> Self {
        Self {
            headers: Duration::from_secs(10),
            silence: Duration::from_secs(45),
            retry: Duration::from_millis(500),
            retry_max: Duration::from_secs(4),
            attempts: 5,
            settle: Duration::from_secs(1),
        }
    }
}

/// What a reconcile needs to read OpenCode and apply what it finds.
#[derive(Clone)]
pub(super) struct StreamContext {
    pub(super) http: reqwest::Client,
    pub(super) base_url: String,
    pub(super) password: String,
    pub(super) parser: Arc<Mutex<OpenCodeParser>>,
    pub(super) subagents: Arc<Mutex<OpenCodeSubagentTracker>>,
    pub(super) timing: StreamTiming,
}

/// The task that follows one server's event stream.
pub(super) struct EventStream {
    pub(super) ctx: StreamContext,
    pub(super) workload: Weak<rein_resources::Tree>,
    pub(super) events_tx: mpsc::Sender<HarnessEvent>,
    pub(super) shutting_down: Arc<AtomicBool>,
    /// Told once the first stream line arrives: the server is writing to
    /// this subscriber, so an event published from then on reaches it.
    pub(super) subscribed: Option<oneshot::Sender<()>>,
}

/// A subscription that did not open.
struct Failure {
    message: String,
    /// A refusal no retry will change (a 4xx other than 408/429).
    permanent: bool,
}

enum Followed {
    /// The stream ended, failed or went silent: reconnect.
    Ended(String),
    /// The session is over (the receiver closed or a fatal frame).
    Stop,
}

enum Step<T> {
    Reconciled(Vec<HarnessEvent>),
    Chunk(T),
}

type Reconcile = std::pin::Pin<Box<dyn std::future::Future<Output = Vec<HarnessEvent>> + Send>>;

impl EventStream {
    pub(super) fn spawn(self) -> tokio::task::JoinHandle<()> {
        tokio::spawn(self.run())
    }

    fn stopped(&self) -> bool {
        self.shutting_down.load(Ordering::SeqCst) || self.events_tx.is_closed()
    }

    async fn run(mut self) {
        let timing = self.ctx.timing;
        let mut failures = 0u32;
        let mut reported = false;
        let mut delay = timing.retry;
        let mut connected = false;
        loop {
            if self.stopped() {
                return;
            }
            let failed = match self.subscribe().await {
                Ok(response) => {
                    failures = 0;
                    reported = false;
                    delay = timing.retry;
                    // The first subscription has nothing to catch up on; every
                    // later one may have missed events.
                    let catch_up = std::mem::replace(&mut connected, true);
                    match self.follow(response, catch_up).await {
                        Followed::Ended(reason) => {
                            tracing::info!(
                                target: "rein_harness::opencode",
                                reason,
                                "opencode event stream ended; resubscribing"
                            );
                            false
                        }
                        Followed::Stop => return,
                    }
                }
                Err(failure) => {
                    failures = failures.saturating_add(1);
                    tracing::warn!(
                        target: "rein_harness::opencode",
                        attempt = failures,
                        reason = failure.message.as_str(),
                        "opencode event stream unavailable"
                    );
                    if !reported
                        && (failure.permanent || failures >= timing.attempts)
                        && !self.stopped()
                    {
                        reported = true;
                        let _ = self
                            .events_tx
                            .send(HarnessEvent::Error {
                                message: failure.message,
                                retryable: !failure.permanent,
                            })
                            .await;
                    }
                    true
                }
            };
            if self.stopped() {
                return;
            }
            tokio::time::sleep(delay).await;
            if failed {
                delay = delay.saturating_mul(2).min(timing.retry_max);
            }
        }
    }

    async fn subscribe(&self) -> Result<reqwest::Response, Failure> {
        let timing = self.ctx.timing;
        // No request-wide timeout: it would also cut the streamed body.
        let request = self
            .ctx
            .http
            .get(format!("{}/api/event", self.ctx.base_url))
            .basic_auth("opencode", Some(&self.ctx.password))
            .header(ACCEPT, "text/event-stream")
            .send();
        let response = match tokio::time::timeout(timing.headers, request).await {
            Err(_) => {
                return Err(Failure {
                    message: format!(
                        "opencode event stream did not answer within {}s",
                        timing.headers.as_secs_f32()
                    ),
                    permanent: false,
                });
            }
            Ok(Err(error)) => {
                return Err(Failure {
                    message: format!("opencode event stream failed: {error}"),
                    permanent: false,
                });
            }
            Ok(Ok(response)) => response,
        };
        let status = response.status();
        if status.is_success() {
            return Ok(response);
        }
        let body = tokio::time::timeout(READ_TIMEOUT, response.text())
            .await
            .ok()
            .and_then(Result::ok)
            .unwrap_or_default();
        Err(Failure {
            message: format!(
                "opencode event stream rejected ({status}): {}",
                truncate(body.trim(), DIAGNOSTIC_CHARS)
            ),
            permanent: status.is_client_error()
                && status != reqwest::StatusCode::REQUEST_TIMEOUT
                && status != reqwest::StatusCode::TOO_MANY_REQUESTS,
        })
    }

    async fn send_all(&self, events: Vec<HarnessEvent>) -> bool {
        for event in events {
            if self.events_tx.send(event).await.is_err() {
                return false;
            }
        }
        true
    }

    async fn follow(&mut self, response: reqwest::Response, catch_up: bool) -> Followed {
        let silence = self.ctx.timing.silence;
        let mut stream = response.bytes_stream();
        let mut lines = SseLines::default();
        let mut finished = false;
        let mut deadline = tokio::time::Instant::now() + silence;
        // Subscribed first, then read: anything newer than the reads arrives
        // on this stream.
        let mut pending: Option<Reconcile> =
            catch_up.then(|| Box::pin(reconcile(self.ctx.clone(), Duration::ZERO)) as Reconcile);
        loop {
            let step = tokio::select! {
                biased;
                events = async { pending.as_mut().expect("guarded").await }, if pending.is_some() => {
                    Step::Reconciled(events)
                }
                next = tokio::time::timeout_at(deadline, stream.next()) => Step::Chunk(next),
            };
            let complete = match step {
                Step::Reconciled(events) => {
                    pending = None;
                    if !self.send_all(events).await {
                        return Followed::Stop;
                    }
                    continue;
                }
                Step::Chunk(Err(_)) => {
                    return Followed::Ended(format!(
                        "no event or heartbeat for {}s",
                        silence.as_secs_f32()
                    ));
                }
                Step::Chunk(Ok(Some(Ok(bytes)))) => {
                    deadline = tokio::time::Instant::now() + silence;
                    if lines.pending().saturating_add(bytes.len())
                        > crate::worker_lines::FRAME_BYTES
                    {
                        if let Some(tree) = self.workload.upgrade() {
                            tree.end_in_background();
                        }
                        let _ = self
                            .events_tx
                            .send(HarnessEvent::Error {
                                message: "OpenCode event exceeded Rein's frame memory limit".into(),
                                retryable: false,
                            })
                            .await;
                        return Followed::Stop;
                    }
                    lines.push(&bytes)
                }
                Step::Chunk(Ok(Some(Err(error)))) => {
                    return Followed::Ended(format!("the stream failed: {error}"));
                }
                Step::Chunk(Ok(None)) if !finished => {
                    finished = true;
                    lines.finish()
                }
                Step::Chunk(Ok(None)) => return Followed::Ended("the server closed it".into()),
            };
            if !complete.is_empty()
                && let Some(subscribed) = self.subscribed.take()
            {
                let _ = subscribed.send(());
            }
            for line in complete {
                let events = route_line(&self.ctx.parser, &self.ctx.subagents, &line);
                if !self.send_all(events).await {
                    return Followed::Stop;
                }
            }
            if pending.is_none() && lock(&self.ctx.parser).take_reconcile_request() {
                pending = Some(Box::pin(reconcile(
                    self.ctx.clone(),
                    self.ctx.timing.settle,
                )));
            }
        }
    }
}

/// Catches up with OpenCode after `delay`, bounded by [`RECONCILE_TIMEOUT`].
/// A read that fails leaves things as they are; the next reconnect or idle
/// tries again.
pub(super) async fn reconcile(ctx: StreamContext, delay: Duration) -> Vec<HarnessEvent> {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    match tokio::time::timeout(RECONCILE_TIMEOUT, reconcile_now(&ctx)).await {
        Ok(Ok(events)) => events,
        Ok(Err(reason)) => {
            tracing::warn!(
                target: "rein_harness::opencode",
                reason,
                "opencode reconcile skipped"
            );
            Vec::new()
        }
        Err(_) => {
            tracing::warn!(target: "rein_harness::opencode", "opencode reconcile timed out");
            Vec::new()
        }
    }
}

async fn reconcile_now(ctx: &StreamContext) -> Result<Vec<HarnessEvent>, String> {
    let Some(own) = lock(&ctx.parser).session_id().map(str::to_owned) else {
        return Ok(Vec::new());
    };
    // What is shown before anything is read: an approval raised live during
    // the reads is not in OpenCode's older list, and must not be withdrawn.
    let (probe, own_before) = {
        let parser = lock(&ctx.parser);
        (parser.turn_probe(), parser.open_approvals())
    };
    let (children, child_before) = {
        let tracker = lock(&ctx.subagents);
        (tracker.live_children(), tracker.open_approvals())
    };
    let mut active = ctx.active_sessions().await?;

    let mut turn_end = None;
    if let Some(probe) = &probe {
        for read in 0..HISTORY_READS {
            if active.contains(&own) {
                break;
            }
            if let Some(end) = ctx.history_end(&own, Some(probe.since_ms)).await? {
                turn_end = Some(end);
                break;
            }
            if read + 1 < HISTORY_READS {
                // The end may not be saved yet.
                tokio::time::sleep(ctx.timing.settle).await;
                active = ctx.active_sessions().await?;
            }
        }
        if turn_end.is_none() && !active.contains(&own) {
            tracing::warn!(
                target: "rein_harness::opencode",
                "opencode is idle, but its history has no end for the open turn yet"
            );
        }
    }

    let mut child_ends = Vec::new();
    for child in &children {
        if !active.contains(child)
            && let Some(end) = ctx.history_end(child, None).await?
        {
            child_ends.push((child.clone(), end));
        }
    }

    let mut listed = Vec::new();
    for session in std::iter::once(&own).chain(
        children
            .iter()
            .filter(|child| !child_ends.iter().any(|(ended, _)| ended == *child)),
    ) {
        match ctx.permissions(session).await {
            Ok(requests) => listed.push((session.clone(), requests)),
            // Unknown is not "none": nothing is withdrawn on a failed read.
            Err(reason) => tracing::warn!(
                target: "rein_harness::opencode",
                reason,
                "opencode permission list failed"
            ),
        }
    }

    let mut events = Vec::new();
    for (session, requests) in listed {
        let ids: HashSet<String> = requests
            .iter()
            .filter_map(|request| request["id"].as_str().map(str::to_owned))
            .collect();
        for request in requests {
            let Some(id) = request["id"].as_str() else {
                continue;
            };
            if request["sessionID"].as_str() != Some(session.as_str())
                || lock(&ctx.parser).has_seen_approval(id)
            {
                continue;
            }
            events.extend(route_value(
                &ctx.parser,
                &ctx.subagents,
                &json!({ "type": "permission.asked", "data": request }),
            ));
        }
        if session == own {
            events.extend(lock(&ctx.parser).withdraw_missing(&own_before, &ids));
        } else {
            let mut tracker = lock(&ctx.subagents);
            let mut gone: Vec<&String> = child_before
                .iter()
                .filter(|(id, asker)| *asker == session && !ids.contains(id))
                .map(|(id, _)| id)
                .collect();
            gone.sort();
            for id in gone {
                if tracker.approval_session(id) == Some(session.as_str()) {
                    events.push(HarnessEvent::ApprovalWithdrawn {
                        approval_id: id.clone(),
                    });
                    events.extend(tracker.note_answered(id));
                }
            }
        }
    }
    for (child, end) in child_ends {
        if let Some(value) = end.event(&child) {
            events.extend(route_value(&ctx.parser, &ctx.subagents, &value));
        }
    }
    if let (Some(probe), Some(end)) = (probe, turn_end) {
        let settled = lock(&ctx.parser).settle_from_history(&probe, &end);
        if !settled.is_empty() {
            tracing::info!(
                target: "rein_harness::opencode",
                outcome = end.outcome.as_str(),
                "settled an opencode turn whose end the event stream missed"
            );
        }
        events.extend(settled);
    }
    Ok(events)
}

/// The reconcile's reads.
impl StreamContext {
    async fn get_json(&self, path: &str, query: &[(&str, &str)]) -> Result<Value, String> {
        let response = self
            .http
            .get(format!("{}{path}", self.base_url))
            .query(query)
            .basic_auth("opencode", Some(&self.password))
            .timeout(READ_TIMEOUT)
            .send()
            .await
            .map_err(|error| format!("GET {path} failed: {error}"))?;
        let status = response.status();
        if !status.is_success() {
            return Err(format!("GET {path} answered {status}"));
        }
        response
            .json()
            .await
            .map_err(|error| format!("GET {path} returned invalid JSON: {error}"))
    }

    /// The sessions OpenCode is running (`GET /api/session/active`:
    /// `{data: {<sessionID>: {type: "running"}}}`).
    async fn active_sessions(&self) -> Result<HashSet<String>, String> {
        let value = self.get_json("/api/session/active", &[]).await?;
        let Some(active) = value["data"].as_object() else {
            return Err("GET /api/session/active had no data".into());
        };
        Ok(active.keys().cloned().collect())
    }

    /// A session's pending permission requests (`GET
    /// /api/session/{id}/permission`: `{data: [request]}`, each shaped like
    /// `permission.asked`'s data).
    async fn permissions(&self, session: &str) -> Result<Vec<Value>, String> {
        let value = self
            .get_json(&format!("/api/session/{session}/permission"), &[])
            .await?;
        value["data"]
            .as_array()
            .cloned()
            .ok_or_else(|| "the permission list had no data".into())
    }

    /// The newest execution end in a session's history, when it is no older
    /// than `since_ms`.
    async fn history_end(
        &self,
        session: &str,
        since_ms: Option<i64>,
    ) -> Result<Option<HistoryEnd>, String> {
        let limit = HISTORY_PAGE.to_string();
        let value = self
            .get_json(
                &format!("/api/session/{session}/message"),
                &[("order", "desc"), ("limit", limit.as_str())],
            )
            .await?;
        let Some(messages) = value["data"].as_array() else {
            return Err("the message list had no data".into());
        };
        Ok(history_end(messages, since_ms))
    }
}

/// Reads the newest `idle` message of a newest-first history page, and the
/// reply text saved after `since_ms` and before that end.
pub(super) fn history_end(messages: &[Value], since_ms: Option<i64>) -> Option<HistoryEnd> {
    let created = |message: &Value| message["time"]["created"].as_f64().unwrap_or(0.0);
    let since = since_ms.map(|ms| ms as f64);
    let index = messages
        .iter()
        .position(|message| message["type"] == "idle")?;
    let idle = &messages[index];
    if since.is_some_and(|since| created(idle) < since) {
        return None;
    }
    let outcome = idle["outcome"].as_str()?.to_owned();
    let mut parts = Vec::new();
    // Older than the end, newer than the turn's start; oldest first.
    for message in messages[index + 1..].iter().rev() {
        if message["type"] != "assistant" || since.is_some_and(|since| created(message) < since) {
            continue;
        }
        let text: String = message["content"]
            .as_array()
            .into_iter()
            .flatten()
            .filter(|part| part["type"] == "text")
            .filter_map(|part| part["text"].as_str())
            .collect();
        if !text.trim().is_empty() {
            parts.push(text);
        }
    }
    Some(HistoryEnd {
        outcome,
        error: idle["error"].clone(),
        created_ms: created(idle),
        text: parts.join("\n\n"),
    })
}
