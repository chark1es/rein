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
//!   permissions and forms (its questions), raising the ones never shown and
//!   withdrawing shown ones OpenCode no longer has. Subagent sessions are
//!   reconciled the same way.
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

use super::forms::{DeclinedForm, Declining, GLOBAL_OWNER, is_form_id};
use super::permissions::SessionRules;
use super::protocol::{HistoryEnd, HistoryPart, TurnProbe};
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
/// After how many failed cancels of a form rein cannot show the person is
/// told that OpenCode still waits. It is tried on until OpenCode confirms.
const DECLINE_ATTEMPTS: u32 = 3;
/// The longest wait between those cancels, in [`StreamTiming::retry_max`]s.
const DECLINE_WAITS: u32 = 8;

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
    pub(super) rules: Arc<SessionRules>,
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

/// What came of asking OpenCode to cancel a form.
enum Cancelled {
    /// It is cancelled.
    Done,
    /// OpenCode has no such form open.
    Gone,
    /// OpenCode still waits for it.
    Failed(String),
    /// The request may have arrived.
    Unanswered(String),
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
        loop {
            if self.stopped() {
                return;
            }
            let failed = match self.subscribe().await {
                Ok(response) => {
                    failures = 0;
                    reported = false;
                    delay = timing.retry;
                    // Every subscription catches up, the first one too: the
                    // session may have been handed over without a stream
                    // (after `SUBSCRIBE_WAIT`), and a turn sent meanwhile can
                    // have started and ended unseen. With no open turn and no
                    // approvals the reconcile is a couple of cheap reads.
                    match self.follow(response).await {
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

    /// Cancels the forms rein could not show, beside the stream: OpenCode
    /// would wait for their answers forever.
    fn decline_forms(&self) {
        let declined = lock(&self.ctx.parser).take_declined_forms();
        for form in declined {
            let ctx = self.ctx.clone();
            // Weak: a form nobody can cancel must not keep the session.
            let events_tx = self.events_tx.downgrade();
            let shutting_down = self.shutting_down.clone();
            tokio::spawn(async move { ctx.decline_form(form, events_tx, shutting_down).await });
        }
    }

    async fn send_all(&self, events: Vec<HarnessEvent>) -> bool {
        for event in events {
            if self.events_tx.send(event).await.is_err() {
                return false;
            }
        }
        true
    }

    async fn follow(&mut self, response: reqwest::Response) -> Followed {
        let silence = self.ctx.timing.silence;
        let mut stream = response.bytes_stream();
        let mut lines = SseLines::default();
        // A reconnect can find the execution still active. Its live end
        // then wins the race with reconciliation, even if tool results or
        // whole text blocks were lost during the gap.
        // Even the first subscription may attach after a prompt was sent.
        let gap = lock(&self.ctx.parser).reconnected();
        let mut finished = false;
        let mut deadline = tokio::time::Instant::now() + silence;
        // Subscribed first, then read: anything newer than the reads arrives
        // on this stream.
        self.ctx.read_rules();
        let mut pending: Option<Reconcile> =
            Some(Box::pin(reconcile(self.ctx.clone(), Duration::ZERO)));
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
                    self.decline_forms();
                    self.ctx.follow_rules();
                    if !self.send_all(events).await {
                        return Followed::Stop;
                    }
                    // An idle that asked for a reconcile while this one ran
                    // gets its own: this one may have read too early.
                    if let Some(wait) = lock(&self.ctx.parser).take_reconcile_request() {
                        pending = Some(Box::pin(reconcile(
                            self.ctx.clone(),
                            self.ctx.timing.settle.saturating_mul(wait),
                        )));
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
                if let Some(probe) = &gap
                    && (line.contains("session.execution.started")
                        || line.contains("session.inbox.delivered"))
                    && let Ok(value) = serde_json::from_str::<Value>(
                        line.trim().strip_prefix("data:").unwrap_or(&line),
                    )
                    && let Some(session) = value["data"]["sessionID"].as_str()
                {
                    let recovered = self.ctx.before_steer(session, probe, &value).await;
                    if !self.send_all(recovered).await {
                        return Followed::Stop;
                    }
                }
                if let Some(probe) = &gap
                    && line.contains("session.execution.")
                    && let Ok(value) = serde_json::from_str::<Value>(
                        line.trim().strip_prefix("data:").unwrap_or(&line),
                    )
                    && let Some(session) = value["data"]["sessionID"].as_str()
                    && let Some(probe) = {
                        let mut parser = lock(&self.ctx.parser);
                        parser.mark_gap_end(session, probe, &value)
                    }
                {
                    let saved = tokio::time::timeout(
                        RECONCILE_TIMEOUT,
                        self.ctx.turn_history(session, &probe, None),
                    )
                    .await;
                    let recovered = {
                        let mut parser = lock(&self.ctx.parser);
                        if parser.turn_probe().as_ref() != Some(&probe) {
                            continue;
                        }
                        match saved {
                            Ok(Ok(Some(end))) => parser.recover_before_end(&probe, &end),
                            _ => vec![incomplete_history()],
                        }
                    };
                    if !self.send_all(recovered).await {
                        return Followed::Stop;
                    }
                }
                let events = route_line(&self.ctx.parser, &self.ctx.subagents, &line);
                self.decline_forms();
                self.ctx.follow_rules();
                if !self.send_all(events).await {
                    return Followed::Stop;
                }
            }
            if pending.is_none()
                && let Some(wait) = lock(&self.ctx.parser).take_reconcile_request()
            {
                pending = Some(Box::pin(reconcile(
                    self.ctx.clone(),
                    self.ctx.timing.settle.saturating_mul(wait),
                )));
            }
        }
    }
}

/// Catches up with OpenCode after `delay`, bounded by [`RECONCILE_TIMEOUT`].
/// A healthy stream may never send another idle. Retry failed reads only
/// while the same execution is still waiting for recovery.
pub(super) async fn reconcile(ctx: StreamContext, delay: Duration) -> Vec<HarnessEvent> {
    if !delay.is_zero() {
        tokio::time::sleep(delay).await;
    }
    let deadline = tokio::time::Instant::now() + RECONCILE_TIMEOUT;
    // One cutoff across all sessions and retries. Leave the final second
    // for applying the lists and history we already have.
    let lists_until = deadline - Duration::from_secs(1);
    let catch_up = async {
        let probe = lock(&ctx.parser).turn_probe();
        let mut result = reconcile_once(&ctx, lists_until).await;
        for backoff in [1, 2] {
            if result.is_ok() || probe.is_none() {
                break;
            }
            tokio::time::sleep(ctx.timing.retry.saturating_mul(backoff)).await;
            if lock(&ctx.parser).turn_probe() != probe {
                break;
            }
            result = reconcile_once(&ctx, lists_until).await;
        }
        result
    };
    match tokio::time::timeout_at(deadline, catch_up).await {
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

async fn reconcile_once(
    ctx: &StreamContext,
    lists_until: tokio::time::Instant,
) -> Result<Vec<HarnessEvent>, String> {
    let Some(own) = lock(&ctx.parser).session_id().map(str::to_owned) else {
        return Ok(Vec::new());
    };
    // What is shown before anything is read: an approval raised live during
    // the reads is not in OpenCode's older list, and must not be withdrawn.
    let (probe, checking, inbox, own_before, declining_before) = {
        let parser = lock(&ctx.parser);
        (
            parser.turn_probe(),
            parser.checking_end(),
            parser.held_inbox(),
            parser.open_approvals(),
            parser.declining(),
        )
    };
    let (children, child_before) = {
        let tracker = lock(&ctx.subagents);
        (tracker.live_children(), tracker.open_approvals())
    };
    if lock(&ctx.parser).awaiting_post() {
        return Ok(Vec::new());
    }
    let mut active = match ctx.active_sessions().await {
        Ok(active) => active,
        Err(reason) => {
            if checking && let Some(probe) = &probe {
                tracing::warn!(%reason, "could not confirm the OpenCode execution end");
                return Ok(lock(&ctx.parser).status_failed(probe));
            }
            return Err(reason);
        }
    };

    if let Some(snapshot) = inbox
        && !active.contains(&own)
    {
        let _read = {
            let mut parser = lock(&ctx.parser);
            if parser.held_inbox().as_ref() != Some(&snapshot) {
                return Ok(Vec::new());
            }
            parser.guard_idle_read()
        };
        return ctx.settle_inbox(&own, snapshot).await;
    }

    // A terminal event without a reliable identity arrived. A busy
    // session still belongs to the newer turn. Recheck until idle or a
    // fresh start. While active it may itself be waiting for an approval
    // lost during the gap, so continue through the normal permission reads.
    let mut turn_end = None;
    let mut idle_read = None;
    if let Some(probe) = &probe {
        if !active.contains(&own) {
            let mut parser = lock(&ctx.parser);
            if parser.turn_probe().as_ref() != Some(probe) {
                return Ok(Vec::new());
            }
            if checking {
                parser.mark_ending(&own, probe);
            } else {
                // Sending into an idle inbox can start a separate execution.
                // Hold admission until this result is applied or abandoned.
                idle_read = Some(parser.guard_idle_read());
            }
        }
        turn_end = ctx.turn_history(&own, probe, Some(&mut active)).await?;
        if checking {
            let mut parser = lock(&ctx.parser);
            if active.contains(&own) {
                parser.confirm_status(probe, true);
            } else if let Some(end) = &turn_end {
                return Ok(parser.settle_from_history(probe, end));
            } else {
                let mut events = parser.confirm_status(probe, false);
                if !events.is_empty() {
                    events.insert(0, incomplete_history());
                }
                return Ok(events);
            }
        }
        if turn_end.is_none() {
            drop(idle_read.take());
        }
        if turn_end.is_none() && !active.contains(&own) {
            tracing::warn!(
                target: "rein_harness::opencode",
                "opencode is idle, but its history has no end for the open turn yet"
            );
        }
    }

    // Catch up each session independently. A missing child history must
    // not discard the parent outcome or delay another session's lists.
    enum SessionRead {
        End(HistoryEnd),
        Lists(Result<Vec<Value>, String>, Result<Vec<Value>, String>),
    }
    let mut reads = Vec::new();
    for session in std::iter::once(&own).chain(&children) {
        let idle_child = session != &own && !active.contains(session);
        if tokio::time::Instant::now() >= lists_until {
            break;
        }
        reads.push(async move {
            if idle_child
                && let Ok(Some(end)) =
                    tokio::time::timeout_at(lists_until, ctx.child_history(session)).await
            {
                return (session, SessionRead::End(end));
            }
            let (permissions, questions) = tokio::join!(
                ctx.requests_until(session, "permission", lists_until),
                ctx.requests_until(session, "form", lists_until),
            );
            (session, SessionRead::Lists(permissions, questions))
        });
    }

    let mut events = Vec::new();
    let mut child_ends = Vec::new();
    for (session, result) in futures::future::join_all(reads).await {
        let (permissions, questions) = match result {
            SessionRead::Lists(permissions, questions) => (permissions, questions),
            SessionRead::End(end) => {
                child_ends.push((session, end));
                continue;
            }
        };
        let mut asks = Vec::new();
        let mut ids = HashSet::new();
        for (event_type, list, result) in [
            ("permission.asked", "permission", permissions),
            ("form.created", "form", questions),
        ] {
            match result {
                Ok(requests) => {
                    ids.extend(
                        requests
                            .iter()
                            .filter_map(|request| request["id"].as_str().map(str::to_owned)),
                    );
                    asks.extend(requests.into_iter().map(|request| (event_type, request)));
                }
                // Unknown is not "none": nothing of this kind is withdrawn
                // on a failed read.
                Err(reason) => {
                    tracing::warn!(
                        target: "rein_harness::opencode",
                        reason,
                        "opencode {list} list failed"
                    );
                    ids.extend(
                        own_before
                            .iter()
                            .chain(child_before.iter().map(|(id, _)| id))
                            .chain(&declining_before)
                            .filter(|id| is_form_id(id) == (list == "form"))
                            .cloned(),
                    );
                }
            }
        }
        for (event_type, request) in asks {
            let Some(id) = request["id"].as_str() else {
                continue;
            };
            if request["sessionID"].as_str() != Some(session.as_str()) {
                continue;
            }
            {
                let mut parser = lock(&ctx.parser);
                if parser.has_seen_approval(id) {
                    parser.decline_again(id);
                    continue;
                }
            }
            events.extend(route_value(
                &ctx.parser,
                &ctx.subagents,
                &match event_type {
                    "form.created" => json!({ "type": event_type, "data": { "form": request } }),
                    _ => json!({ "type": event_type, "data": request }),
                },
            ));
        }
        lock(&ctx.parser).note_declined_missing(session, &declining_before, &ids);
        if session == &own {
            events.extend(lock(&ctx.parser).withdraw_missing(&own_before, &ids));
        } else {
            let mut withdrawn = Vec::new();
            let mut tracker = lock(&ctx.subagents);
            let mut gone: Vec<&String> = child_before
                .iter()
                .filter(|(id, asker)| asker == session && !ids.contains(id))
                .map(|(id, _)| id)
                .collect();
            gone.sort();
            for id in gone {
                if tracker.approval_session(id) == Some(session.as_str()) {
                    events.push(HarnessEvent::ApprovalWithdrawn {
                        approval_id: id.clone(),
                    });
                    events.extend(tracker.note_answered(id));
                    withdrawn.push(id);
                }
            }
            // The parser is never locked while the tracker is.
            drop(tracker);
            for id in withdrawn {
                lock(&ctx.parser).note_answered(id);
            }
        }
    }
    for (child, end) in child_ends {
        if let Some(value) = end.event(child) {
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

fn incomplete_history() -> HarnessEvent {
    HarnessEvent::Notice {
        message: "OpenCode finished, but Rein could not read the full reply. Some text or tool results may be missing.".into(),
    }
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

    async fn child_history(&self, session: &str) -> Option<HistoryEnd> {
        for backoff in [0, 1, 2] {
            if backoff > 0 {
                tokio::time::sleep(self.timing.retry.saturating_mul(backoff)).await;
            }
            match self.history_end(session, None).await {
                Ok(end) => return end,
                Err(reason) => tracing::warn!(%reason, "could not read OpenCode subagent history"),
            }
        }
        None
    }

    // The stream may send only heartbeats until the person answers.
    // Retry a missing list independently within the shared time budget.
    async fn requests_until(
        &self,
        session: &str,
        list: &str,
        deadline: tokio::time::Instant,
    ) -> Result<Vec<Value>, String> {
        let read = async {
            let mut result = self.requests(session, list).await;
            for backoff in [1, 2] {
                if result.is_ok() {
                    break;
                }
                tokio::time::sleep(self.timing.retry.saturating_mul(backoff)).await;
                result = self.requests(session, list).await;
            }
            result
        };
        tokio::select! {
            biased;
            _ = tokio::time::sleep_until(deadline) => Err("list deadline reached".to_owned()),
            result = read => result,
        }
    }

    /// What a session waits for the person on: its pending permission
    /// requests or its pending forms (`GET /api/session/{id}/permission` or
    /// `/form`: `{data: [request]}`, each shaped like `permission.asked`'s
    /// data or `form.created`'s `form`).
    async fn requests(&self, session: &str, list: &str) -> Result<Vec<Value>, String> {
        let value = self
            .get_json(&format!("/api/session/{session}/{list}"), &[])
            .await?;
        value["data"]
            .as_array()
            .cloned()
            .ok_or_else(|| format!("the {list} list had no data"))
    }

    /// Keeps the permission rules in step with OpenCode's agents and with the
    /// subagents that start, beside the stream.
    fn follow_rules(&self) {
        let news = lock(&self.subagents).take_rules_news();
        if news.agents_changed {
            self.read_rules();
        }
        for child in news.adopt {
            let rules = self.rules.clone();
            tokio::spawn(async move { rules.adopt(child).await });
        }
    }

    /// Reads the agents' rules again, beside the stream.
    fn read_rules(&self) {
        let children = lock(&self.subagents).children();
        let rules = self.rules.clone();
        tokio::spawn(async move { rules.refresh(children).await });
    }

    /// Cancels one form until OpenCode confirms that it is gone, or its turn
    /// ends. Only then is the person told that it was dismissed. When that
    /// does not work, they are told once that OpenCode waits: they can stop
    /// the turn, which ends the question too.
    async fn decline_form(
        self,
        form: DeclinedForm,
        events_tx: mpsc::WeakSender<HarnessEvent>,
        shutting_down: Arc<AtomicBool>,
    ) {
        let longest = self.timing.retry_max.saturating_mul(DECLINE_WAITS);
        let mut delay = self.timing.retry;
        let mut attempts = 0u32;
        // An attempt went out whose answer never came.
        let mut unanswered = false;
        let dismissed = loop {
            let state = lock(&self.parser).declining_state(&form.id);
            match state {
                Declining::Open => {}
                Declining::Closed => break unanswered,
                Declining::Gone => break false,
            }
            if shutting_down.load(Ordering::SeqCst) || events_tx.upgrade().is_none() {
                return;
            }
            let reason = match self.cancel_declined(&form).await {
                Cancelled::Done => break true,
                Cancelled::Gone => break unanswered,
                Cancelled::Failed(reason) => reason,
                Cancelled::Unanswered(reason) => {
                    unanswered = true;
                    reason
                }
            };
            attempts = attempts.saturating_add(1);
            tracing::warn!(
                target: "rein_harness::opencode",
                attempts,
                reason,
                "could not cancel an opencode form rein cannot show"
            );
            if attempts == DECLINE_ATTEMPTS {
                let message = format!(
                    "OpenCode asked for {}, which rein cannot show, and waits for an \
                         answer. Dismissing the question failed ({reason}); rein keeps trying. \
                         Stop the turn if you do not want to wait.",
                    form.reason
                );
                tell(&events_tx, message).await;
            }
            // OpenCode naming the form again, or its end, comes first.
            let _ = tokio::time::timeout(delay, form.news.notified()).await;
            delay = delay.saturating_mul(2).min(longest);
        };
        lock(&self.parser).finish_declining(&form.id);
        if dismissed {
            let message = format!(
                "OpenCode asked for {}, which rein cannot show. \
                 The question was dismissed and the agent told so.",
                form.reason
            );
            tell(&events_tx, message).await;
        }
    }

    /// Asks OpenCode once to cancel a form.
    async fn cancel_declined(&self, form: &DeclinedForm) -> Cancelled {
        let sent = super::cancel_form(
            &self.http,
            &self.base_url,
            &form.session,
            &form.id,
            Some(&form.message),
        )
        .basic_auth("opencode", Some(&self.password))
        .timeout(READ_TIMEOUT)
        .send()
        .await;
        let status = match sent {
            Ok(response) => response.status(),
            Err(error) => return Cancelled::Unanswered(error.without_url().to_string()),
        };
        if status.is_success() {
            return Cancelled::Done;
        }
        if matches!(status.as_u16(), 404 | 409 | 410) {
            return Cancelled::Gone;
        }
        // Another refusal says nothing about the form: only its session's
        // list does. None names a form filed under no session.
        if form.session != GLOBAL_OWNER
            && let Ok(open) = self.requests(&form.session, "form").await
            && !open
                .iter()
                .any(|open| open["id"].as_str() == Some(form.id.as_str()))
        {
            return Cancelled::Gone;
        }
        Cancelled::Failed(status.to_string())
    }

    /// A steer can be waiting for the next execution even while the session
    /// is idle. Check the inbox first, then look for positive receipts and
    /// confirm that no new execution began during the reads.
    async fn settle_inbox(
        &self,
        session: &str,
        snapshot: (u64, Vec<String>),
    ) -> Result<Vec<HarnessEvent>, String> {
        let inbox = self
            .get_json(&format!("/api/session/{session}/inbox"), &[])
            .await?;
        let items = inbox["data"].as_array().ok_or("the inbox had no data")?;
        for item in items {
            let id = item["id"].as_str().ok_or("inbox item without an id")?;
            if snapshot.1.iter().any(|pending| pending == id) {
                return Ok(Vec::new());
            }
        }
        let history = self.message_page(session).await?;
        let messages = history["data"]
            .as_array()
            .ok_or("the message list had no data")?;
        // A newer prompt or reply may already be running without its SSE
        // start. Never attach that execution's receipts to the held end.
        let complete = messages
            .iter()
            .position(|m| matches!(m["type"].as_str(), Some("idle" | "user" | "assistant")))
            .filter(|&index| messages[index]["type"] == "idle")
            .map_or(&[][..], |index| &messages[index..]);
        if self.active_sessions().await?.contains(session) {
            return Ok(Vec::new());
        }
        let mut parser = lock(&self.parser);
        if parser.held_inbox().as_ref() != Some(&snapshot) {
            return Ok(Vec::new());
        }
        // An idle session with no saved end uses the same bounded wait
        // as an idle page without proof of delivery.
        Ok(parser.settle_inbox_history(complete))
    }

    /// A live end can beat its history write. Retry both missing rows and
    /// failed reads. When idle is our only evidence, recheck it each time.
    async fn turn_history(
        &self,
        session: &str,
        probe: &TurnProbe,
        mut active: Option<&mut HashSet<String>>,
    ) -> Result<Option<HistoryEnd>, String> {
        for read in 0..HISTORY_READS {
            if read != 0 {
                tokio::time::sleep(self.timing.settle).await;
                if let Some(active) = active.as_deref_mut() {
                    *active = self.active_sessions().await?;
                }
            }
            if active
                .as_ref()
                .is_some_and(|sessions| sessions.contains(session))
                || lock(&self.parser).turn_probe().as_ref() != Some(probe)
            {
                break;
            }
            match self.history_end(session, Some(probe.since_ms)).await {
                Ok(Some(end)) => return Ok(Some(end)),
                Ok(None) => {}
                Err(reason) => tracing::warn!(%reason, "could not read OpenCode history"),
            }
        }
        Ok(None)
    }

    // Routing the live start clears the original prefix. Retry one failed
    // read here while that prefix still belongs to the same turn.
    async fn before_steer(
        &self,
        session: &str,
        probe: &TurnProbe,
        value: &Value,
    ) -> Vec<HarnessEvent> {
        for attempt in 0..2 {
            if attempt != 0 {
                tokio::time::sleep(self.timing.retry).await;
            }
            if !lock(&self.parser).steer_boundary(probe, value) {
                return Vec::new();
            }
            if let Ok(page) = self.message_page(session).await
                && let Some(messages) = page["data"].as_array()
            {
                return lock(&self.parser).before_steer(probe, value, messages);
            }
        }
        if !lock(&self.parser).steer_boundary(probe, value) {
            return Vec::new();
        }
        vec![HarnessEvent::Notice {
            message: "Rein could not read OpenCode's reply before the steer. Some text or tool results may be missing.".into(),
        }]
    }

    async fn message_page(&self, session: &str) -> Result<Value, String> {
        self.get_json(
            &format!("/api/session/{session}/message"),
            &[("order", "desc"), ("limit", &HISTORY_PAGE.to_string())],
        )
        .await
    }

    /// The newest execution end in a session's history, when it is no older
    /// than `since_ms`.
    async fn history_end(
        &self,
        session: &str,
        since_ms: Option<i64>,
    ) -> Result<Option<HistoryEnd>, String> {
        let value = self.message_page(session).await?;
        let Some(messages) = value["data"].as_array() else {
            return Err("the message list had no data".into());
        };
        if let Some(since) = since_ms
            && let Some(index) = messages
                .iter()
                .position(|message| message["type"] == "idle")
        {
            if messages[..index]
                .iter()
                .any(|message| matches!(message["type"].as_str(), Some("user" | "assistant")))
            {
                return Ok(None);
            }
            return Ok(lock(&self.parser).open_history_end(&messages[index..], since));
        }
        Ok(history_end(messages, since_ms))
    }
}

/// Shows a notice in the thread, while its session is there.
async fn tell(events_tx: &mpsc::WeakSender<HarnessEvent>, message: String) {
    if let Some(events_tx) = events_tx.upgrade() {
        let _ = events_tx.send(HarnessEvent::Notice { message }).await;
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
    let outcome = idle["outcome"].as_str().unwrap_or_default().to_owned();
    let mut parts = Vec::new();
    // Older than the end, newer than the turn's start; oldest first.
    let current = &messages[index + 1..];
    let count = current
        .iter()
        .take_while(|message| message["type"] != "idle")
        .count();
    for message in current[..count].iter().rev() {
        if message["type"] != "assistant" || since.is_some_and(|since| created(message) < since) {
            continue;
        }
        let id = message["id"].as_str().unwrap_or_default();
        let mut ordinal = 0;
        let mut starts_message = true;
        for part in message["content"].as_array().into_iter().flatten() {
            match part["type"].as_str() {
                Some("text") => {
                    let text = part["text"].as_str().unwrap_or_default();
                    parts.push(HistoryPart::Text {
                        starts_message,
                        message: id.to_owned(),
                        ordinal,
                        text: text.to_owned(),
                    });
                    starts_message &= text.is_empty();
                    ordinal += 1;
                }
                Some("tool") => parts.push(HistoryPart::Tool(part.clone())),
                _ => {}
            }
        }
    }
    Some(HistoryEnd {
        idle_id: idle["id"].as_str().map(str::to_owned),
        outcome,
        error: idle["error"].clone(),
        created_ms: created(idle),
        parts,
    })
}

#[cfg(test)]
mod tests {
    use rein_protocol::{NativeSubagentStatus, TurnStatus};
    use tokio::io::{AsyncReadExt, AsyncWriteExt};

    use super::*;

    const OWN: &str = "ses_own";

    /// How the fake `opencode serve` answers one request.
    enum Reply {
        Json(u16, Value),
        /// Event-stream headers, then these events; `hold` keeps the
        /// connection open (and silent) afterwards, else it closes.
        Events {
            events: Vec<Value>,
            hold: bool,
        },
        /// Accepts the request and never answers.
        Hang,
        /// Accepts the request and hangs up.
        Close,
    }

    type Handler = Arc<dyn Fn(&str, usize) -> Reply + Send + Sync>;

    struct Fake {
        url: String,
        log: Arc<Mutex<Vec<String>>>,
    }

    impl Fake {
        fn count(&self, prefix: &str) -> usize {
            lock(&self.log)
                .iter()
                .filter(|line| line.starts_with(prefix))
                .count()
        }
    }

    /// Serves `handler(path, nth request to that path)` on a loopback port.
    async fn fake(handler: Handler) -> Fake {
        let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
        let url = format!("http://{}", listener.local_addr().unwrap());
        let log = Arc::new(Mutex::new(Vec::<String>::new()));
        let counts = Arc::new(Mutex::new(std::collections::HashMap::<String, usize>::new()));
        let served = log.clone();
        tokio::spawn(async move {
            loop {
                let Ok((mut socket, _)) = listener.accept().await else {
                    return;
                };
                let handler = handler.clone();
                let log = served.clone();
                let counts = counts.clone();
                tokio::spawn(async move {
                    let mut buffer = Vec::new();
                    let mut chunk = [0u8; 4096];
                    let end = loop {
                        let Ok(read) = socket.read(&mut chunk).await else {
                            return;
                        };
                        if read == 0 {
                            return;
                        }
                        buffer.extend_from_slice(&chunk[..read]);
                        if let Some(end) = buffer.windows(4).position(|w| w == b"\r\n\r\n") {
                            break end;
                        }
                    };
                    let head = String::from_utf8_lossy(&buffer[..end]).to_string();
                    let target = head
                        .split_whitespace()
                        .nth(1)
                        .unwrap_or_default()
                        .to_owned();
                    let path = target.split('?').next().unwrap_or_default().to_owned();
                    let nth = {
                        let mut counts = lock(&counts);
                        let n = counts.entry(path.clone()).or_default();
                        *n += 1;
                        *n
                    };
                    lock(&log).push(target);
                    match handler(&path, nth) {
                        Reply::Json(status, body) => {
                            let body = body.to_string();
                            let head = format!(
                                "HTTP/1.1 {status} X\r\ncontent-type: application/json\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                                body.len()
                            );
                            let _ = socket.write_all(head.as_bytes()).await;
                            let _ = socket.write_all(body.as_bytes()).await;
                        }
                        Reply::Events { events, hold } => {
                            let _ = socket
                                .write_all(b"HTTP/1.1 200 OK\r\ncontent-type: text/event-stream\r\nconnection: close\r\n\r\n")
                                .await;
                            for event in events {
                                let _ = socket
                                    .write_all(format!("data: {event}\n\n").as_bytes())
                                    .await;
                            }
                            let _ = socket.flush().await;
                            if hold {
                                std::future::pending::<()>().await;
                            }
                        }
                        Reply::Hang => std::future::pending::<()>().await,
                        Reply::Close => {}
                    }
                });
            }
        });
        Fake { url, log }
    }

    fn timing() -> StreamTiming {
        StreamTiming {
            headers: Duration::from_millis(300),
            silence: Duration::from_millis(400),
            retry: Duration::from_millis(20),
            retry_max: Duration::from_millis(50),
            attempts: 3,
            settle: Duration::from_millis(30),
        }
    }

    struct Running {
        parser: Arc<Mutex<OpenCodeParser>>,
        rx: mpsc::Receiver<HarnessEvent>,
        subscribed: oneshot::Receiver<()>,
        _task: tokio::task::JoinHandle<()>,
    }

    /// A stream for session `OWN` with a turn rein sent at `since`.
    fn follow(url: &str, since: Option<i64>) -> Running {
        follow_with(url, since, timing())
    }

    /// [`follow`] with its own timing.
    fn follow_with(url: &str, since: Option<i64>, timing: StreamTiming) -> Running {
        follow_ruled(url, since, timing, |rules| rules)
    }

    /// [`follow_with`], its permission rules set up by `rules`.
    fn follow_ruled(
        url: &str,
        since: Option<i64>,
        timing: StreamTiming,
        rules: impl FnOnce(SessionRules) -> SessionRules,
    ) -> Running {
        let parser = Arc::new(Mutex::new(OpenCodeParser::new()));
        lock(&parser).adopt_session(OWN);
        if let Some(since) = since {
            lock(&parser).begin_send(since);
        }
        let (events_tx, rx) = mpsc::channel(256);
        let (subscribed_tx, subscribed) = oneshot::channel();
        let task = EventStream {
            ctx: StreamContext {
                http: reqwest::Client::new(),
                base_url: url.to_owned(),
                password: "pw".into(),
                parser: parser.clone(),
                subagents: Arc::default(),
                rules: Arc::new(rules(SessionRules::new(
                    reqwest::Client::new(),
                    url.to_owned(),
                    "pw".into(),
                    "/work".into(),
                    events_tx.downgrade(),
                ))),
                timing,
            },
            workload: Weak::new(),
            events_tx,
            shutting_down: Arc::new(AtomicBool::new(false)),
            subscribed: Some(subscribed_tx),
        }
        .spawn();
        Running {
            parser,
            rx,
            subscribed,
            _task: task,
        }
    }

    /// Events until `done` holds for one of them, or `within` passes.
    async fn collect(
        rx: &mut mpsc::Receiver<HarnessEvent>,
        within: Duration,
        done: impl Fn(&HarnessEvent) -> bool,
    ) -> Vec<HarnessEvent> {
        let mut events = Vec::new();
        let deadline = tokio::time::Instant::now() + within;
        while let Ok(Some(event)) = tokio::time::timeout_at(deadline, rx.recv()).await {
            let stop = done(&event);
            events.push(event);
            if stop {
                break;
            }
        }
        events
    }

    fn now() -> i64 {
        chrono::Utc::now().timestamp_millis()
    }

    fn ev(event_type: &str, data: Value) -> Value {
        json!({ "id": "evt", "created": now(), "type": event_type, "data": data })
    }

    fn own(event_type: &str) -> Value {
        ev(event_type, json!({ "sessionID": OWN }))
    }

    fn connected() -> Value {
        json!({ "id": "evt", "type": "server.connected", "data": {} })
    }

    fn page(messages: Vec<Value>) -> Reply {
        Reply::Json(200, json!({ "data": messages, "cursor": {} }))
    }

    fn idle(outcome: &str, created: i64) -> Value {
        json!({ "id": "msg_idle", "type": "idle", "time": { "created": created }, "outcome": outcome })
    }

    fn ended(events: &[HarnessEvent]) -> Vec<TurnStatus> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::TurnCompleted { status, .. } => Some(*status),
                _ => None,
            })
            .collect()
    }

    fn errors(events: &[HarnessEvent]) -> Vec<(String, bool)> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Error { message, retryable } => Some((message.clone(), *retryable)),
                _ => None,
            })
            .collect()
    }

    fn is_end(event: &HarnessEvent) -> bool {
        matches!(event, HarnessEvent::TurnCompleted { .. })
    }

    /// A config edit while the stream was down sent an `agent.updated` nobody
    /// got: the new stream reads the rules again.
    #[tokio::test]
    async fn a_reconnect_reads_the_permission_rules_again() {
        let fake = fake(Arc::new(|path, nth| match path {
            "/api/event" => Reply::Events {
                events: vec![connected()],
                hold: nth > 1,
            },
            "/api/plugin" => Reply::Json(
                200,
                json!({ "data": [{ "id": "opencode.config.agent", "state": { "status": "active" } }] }),
            ),
            "/api/agent" => {
                let effect = if nth == 1 { "ask" } else { "deny" };
                Reply::Json(
                    200,
                    json!({ "data": [{ "id": "build", "permissions": [
                        { "action": "*", "resource": "*", "effect": "allow" },
                        { "action": "shell", "resource": "rm *", "effect": effect },
                    ] }] }),
                )
            }
            _ => Reply::Json(200, json!({ "data": [] })),
        }))
        .await;
        let _running = follow_ruled(&fake.url, None, timing(), |rules| {
            rules.opened(OWN, rein_protocol::RuntimeMode::FullAccess)
        });
        let session = format!("/api/session/{OWN}");
        let written = || lock(&fake.log).iter().filter(|at| **at == session).count();
        tokio::time::timeout(Duration::from_secs(5), async {
            while written() < 2 {
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await
        .expect("the changed rules are written");
        assert!(fake.count("/api/event") >= 2);
    }

    async fn reconcile_now(ctx: &StreamContext) -> Result<Vec<HarnessEvent>, String> {
        reconcile_once(ctx, tokio::time::Instant::now() + RECONCILE_TIMEOUT).await
    }

    async fn idle_history(parser: OpenCodeParser, history: Vec<Value>) -> StreamContext {
        let fake = fake(Arc::new(move |path, _| match path {
            "/api/session/active" => Reply::Json(200, json!({"data":{}})),
            "/api/session/ses_own/message" => page(history.clone()),
            _ => page(vec![]),
        }))
        .await;
        history_context(parser, &fake)
    }

    fn history_context(parser: OpenCodeParser, fake: &Fake) -> StreamContext {
        let (tx, _rx) = mpsc::channel(1);
        StreamContext {
            http: reqwest::Client::new(),
            base_url: fake.url.clone(),
            password: "pw".into(),
            parser: Arc::new(Mutex::new(parser)),
            subagents: Arc::default(),
            rules: Arc::new(SessionRules::new(
                reqwest::Client::new(),
                fake.url.clone(),
                "pw".into(),
                "/work".into(),
                tx.downgrade(),
            )),
            timing: timing(),
        }
    }

    #[tokio::test]
    async fn missed_ends_restore_the_open_reply_then_each_steer_in_order() {
        for (ids, count, live) in [
            (false, 1, true),
            (true, 1, true),
            (false, 2, true),
            (true, 2, true),
            (false, 2, false),
            (true, 2, false),
        ] {
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            if live {
                parser.begin_send(100);
                parser.push_value(&ev(
                    "session.execution.started",
                    json!({"sessionID":OWN,"executionID":"run0"}),
                ));
                parser.push_value(&ev(
                    "session.text.delta",
                    json!({"sessionID":OWN,"assistantMessageID":"a0","delta":"open"}),
                ));
            } else {
                parser.begin_post(100, Some("u0".into()));
                parser.posted();
            }
            let mut history = Vec::new();
            for run in (0..=count).rev() {
                let mut end = idle("succeeded", 200 + run);
                end["id"] = json!(format!("idle{run}"));
                if ids {
                    end["executionID"] = json!(format!("run{run}"));
                }
                history.push(end);
                let reply = if run == 0 {
                    "open tail".into()
                } else {
                    format!("reply{run}")
                };
                history.push(json!({"id":format!("a{run}"),"type":"assistant",
                    "content":[{"type":"text","text":reply}]}));
                history.push(json!({"id":format!("u{run}"),"type":"user"}));
            }
            let mut expected = vec![if live { " tail" } else { "open tail" }.to_string()];
            for run in 1..=count {
                parser
                    .admission
                    .begin(format!("u{run}"), format!("tag{run}"));
                expected.extend([format!("tag{run}"), format!("reply{run}")]);
            }
            let ctx = idle_history(parser, history).await;
            let mut events = reconcile_now(&ctx).await.unwrap();
            assert!(ended(&events).is_empty());
            assert!(lock(&ctx.parser).held_inbox().is_some());
            events.extend(reconcile_now(&ctx).await.unwrap());
            let restored: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    HarnessEvent::TextDelta { text } => Some(text.clone()),
                    HarnessEvent::SteerReceipt {
                        steer_id,
                        accepted: true,
                    } => Some(steer_id.clone()),
                    _ => None,
                })
                .collect();
            assert_eq!(restored, expected);
            assert_eq!(ended(&events), [TurnStatus::Completed]);
            assert!(is_end(events.last().unwrap()));
            assert!(lock(&ctx.parser).take_reconcile_request().is_none());
        }
    }

    #[tokio::test]
    async fn reconnecting_mid_steer_preserves_the_original_then_the_steer_once() {
        for ended_live in [false, true] {
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_post(100, Some("prompt".into()));
            parser.posted();
            parser.admission.begin("follow".into(), "tag".into());
            parser.reconnected();
            let mut events = parser.push_value(&ev(
                "session.text.delta",
                json!({"sessionID":OWN,"assistantMessageID":"late","delta":"tail"}),
            ));
            if ended_live {
                events.extend(parser.push_value(&ev(
                    "session.text.ended",
                    json!({"sessionID":OWN,"assistantMessageID":"late","text":"second tail"}),
                )));
            }
            events.extend(parser.push_value(&own("session.execution.succeeded")));
            let ctx = idle_history(parser, vec![
                idle("succeeded", 300),
                json!({"type":"assistant","id":"late","content":[{"type":"text","text":"second tail"}]}),
                json!({"type":"user","id":"follow"}),
                json!({"type":"idle","id":"original","outcome":"succeeded","time":{"created":200}}),
                json!({"type":"assistant","id":"early","content":[{"type":"text","text":"first"}]}),
                json!({"type":"user","id":"prompt"}),
            ]).await;
            events.extend(reconcile_now(&ctx).await.unwrap());
            events.extend(reconcile_now(&ctx).await.unwrap());
            let visible: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    HarnessEvent::TextDelta { text } => Some(text.as_str()),
                    HarnessEvent::SteerReceipt {
                        steer_id,
                        accepted: true,
                    } => Some(steer_id.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(visible, ["first", "tag", "second tail"]);
            assert_eq!(ended(&events), [TurnStatus::Completed]);
        }
    }

    #[tokio::test]
    async fn live_steer_after_a_gap_streams_and_finishes_with_its_own_result() {
        for separate in [false, true] {
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_post(100, Some("prompt".into()));
            parser.posted();
            parser.push_value(&own("session.execution.started"));
            let delta = |id: &str, text: &str| {
                ev(
                    "session.text.delta",
                    json!({"sessionID":OWN,"assistantMessageID":id,"delta":text}),
                )
            };
            let mut events = parser.push_value(&delta("early", "one"));
            parser.admission.begin("follow".into(), "tag".into());
            let gap = parser.reconnected().unwrap();
            let mut history = vec![
                idle("failed", 400),
                json!({"type":"assistant","id":"late","content":[{"type":"text","text":"two"}]}),
                json!({"type":"user","id":"follow"}),
            ];
            if separate {
                history.push(json!({"type":"idle","id":"first-end","outcome":"succeeded","time":{"created":200}}));
            }
            history.extend([
                json!({"type":"assistant","id":"early","content":[{"type":"text","text":"one tail"}]}),
                json!({"type":"user","id":"prompt"}),
            ]);
            if separate {
                let start = own("session.execution.started");
                events.extend(parser.before_steer(&gap, &start, &history));
                events.extend(parser.push_value(&start));
            } else {
                events.extend(parser.push_value(&delta("early", " tail")));
            }
            let delivered = ev(
                "session.inbox.delivered",
                json!({"sessionID":OWN,"inboxID":"follow"}),
            );
            events.extend(parser.before_steer(&gap, &delivered, &history));
            events.extend(parser.push_value(&delivered));
            let live = parser.push_value(&delta("late", "two"));
            assert!(matches!(live.as_slice(), [HarnessEvent::TextDelta { text }] if text == "two"));
            events.extend(live);
            events.extend(parser.push_value(&own("session.execution.failed")));
            let ctx = idle_history(parser, history).await;
            events.extend(reconcile_now(&ctx).await.unwrap());
            let visible: Vec<_> = events
                .iter()
                .filter_map(|event| match event {
                    HarnessEvent::TextDelta { text } => Some(text.as_str()),
                    HarnessEvent::SteerReceipt {
                        steer_id,
                        accepted: true,
                    } => Some(steer_id.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(visible, ["one", " tail", "tag", "two"]);
            assert_eq!(ended(&events), [TurnStatus::Failed]);
        }
    }

    #[tokio::test]
    async fn a_failed_read_before_a_live_steer_gets_one_retry_then_warns() {
        for recovers in [true, false] {
            let server = fake(Arc::new(move |path, nth| match path {
                "/api/session/ses_own/message" if recovers && nth == 2 => page(vec![
                    idle("succeeded", 200),
                    json!({"type":"assistant","id":"a","content":[{"type":"text","text":"one tail"}]}),
                    json!({"type":"user","id":"prompt"}),
                ]),
                _ => Reply::Json(503, json!({})),
            }))
            .await;
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_post(100, Some("prompt".into()));
            parser.posted();
            parser.push_value(&ev(
                "session.text.delta",
                json!({"sessionID":OWN,"assistantMessageID":"a","delta":"one"}),
            ));
            parser.admission.begin("follow".into(), "tag".into());
            let gap = parser.reconnected().unwrap();
            let ctx = history_context(parser, &server);
            let start = own("session.execution.started");
            let events = ctx.before_steer(OWN, &gap, &start).await;
            assert_eq!(server.count("/api/session/ses_own/message"), 2);
            if recovers {
                assert!(
                    matches!(events.as_slice(), [HarnessEvent::TextDelta { text }] if text == " tail")
                );
            } else {
                assert!(matches!(events.as_slice(), [HarnessEvent::Notice { .. }]));
            }
        }
    }

    #[test]
    fn an_older_steer_copy_cannot_discard_the_live_words() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_post(100, Some("prompt".into()));
        parser.posted();
        parser.admission.begin("follow".into(), "tag".into());
        let probe = parser.reconnected().unwrap();
        parser.push_value(&ev(
            "session.text.delta",
            json!({"sessionID":OWN,"assistantMessageID":"late","delta":"fresh"}),
        ));
        parser.push_value(&ev(
            "session.text.ended",
            json!({"sessionID":OWN,"assistantMessageID":"late","text":"old"}),
        ));
        let mut original = saved_blocks("early", &["first"]);
        original.idle_id = Some("early-end".into());
        parser.settle_from_history(&probe, &original);
        let events = parser.settle_inbox_history(&[
            idle("succeeded", 400),
            json!({"type":"assistant","id":"late","content":[{"type":"text","text":"old"}]}),
            json!({"type":"user","id":"follow"}),
        ]);
        assert!(
            matches!(events.as_slice(), [
            HarnessEvent::SteerReceipt { accepted: true, .. },
            HarnessEvent::TextDelta { text },
            HarnessEvent::TurnCompleted { .. }
        ] if text == "fresh"),
            "{events:?}"
        );
    }

    #[tokio::test]
    async fn a_later_unrelated_execution_does_not_hide_the_open_one() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        parser.push_value(&ev(
            "session.execution.started",
            json!({"sessionID":OWN,"executionID":"original"}),
        ));
        let ctx = idle_history(
            parser,
            vec![
                json!({"type":"idle","executionID":"other","outcome":"failed"}),
                json!({"type":"assistant","id":"other-reply"}),
                json!({"type":"idle","executionID":"original","outcome":"succeeded"}),
                json!({"type":"assistant","id":"ours","content":[{"type":"text","text":"saved"}]}),
            ],
        )
        .await;
        let events = reconcile_now(&ctx).await.unwrap();
        assert_eq!(ended(&events), [TurnStatus::Completed]);
        assert!(matches!(&events[0], HarnessEvent::TextDelta { text } if text == "saved"));
    }

    #[tokio::test]
    async fn a_failed_steer_does_not_hide_a_later_delivery_in_the_same_gap() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        parser.admission.begin("a".into(), "first".into());
        parser.admission.begin("b".into(), "second".into());
        parser.push_value(&own("session.execution.succeeded"));
        let ctx = idle_history(
            parser,
            vec![
                idle("succeeded", 400),
                json!({"type":"assistant","content":[{"type":"text","text":"last answer"}]}),
                json!({"type":"user","id":"b"}),
                json!({"type":"idle","id":"first-end","outcome":"failed","time":{"created":300}}),
                json!({"type":"user","id":"a"}),
            ],
        )
        .await;
        let events = reconcile_now(&ctx).await.unwrap();
        assert!(
            matches!(events.as_slice(), [
            HarnessEvent::SteerReceipt { steer_id: first, accepted: true },
            HarnessEvent::Error { .. },
            HarnessEvent::SteerReceipt { steer_id: second, accepted: true },
            HarnessEvent::TextDelta { text },
            HarnessEvent::TurnCompleted { status: TurnStatus::Completed, .. }
        ] if first == "first" && second == "second" && text == "last answer"),
            "{events:?}"
        );
        assert!(lock(&ctx.parser).held_inbox().is_none());
    }

    #[tokio::test]
    async fn an_empty_idle_inbox_with_an_unfinished_history_page_stops_polling() {
        for page in [
            vec![],
            vec![json!({"type":"user","id":"steer"}), idle("succeeded", 150)],
        ] {
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_send(100);
            parser.admission.begin("steer".into(), "tag".into());
            parser.push_value(&own("session.execution.succeeded"));
            let ctx = idle_history(parser, page).await;
            for _ in 0..2 {
                assert!(reconcile_now(&ctx).await.unwrap().is_empty());
            }
            let events = reconcile_now(&ctx).await.unwrap();
            assert!(
                matches!(
                    events.as_slice(),
                    [
                        HarnessEvent::Notice { .. },
                        HarnessEvent::TurnCompleted {
                            status: TurnStatus::Completed,
                            ..
                        }
                    ]
                ),
                "{events:?}"
            );
            assert!(lock(&ctx.parser).take_reconcile_request().is_none());
        }
    }

    #[test]
    fn a_full_failed_page_without_a_receipt_leaves_delivery_uncertain_and_stops_polling() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        parser.admission.begin("steer".into(), "tag".into());
        parser.push_value(&own("session.execution.succeeded"));
        let mut page = vec![idle("failed", 500)];
        page.resize(HISTORY_PAGE, json!({"type":"assistant","id":"unrelated"}));
        for _ in 0..2 {
            assert!(parser.settle_inbox_history(&page).is_empty());
        }
        let events = parser.settle_inbox_history(&page);
        assert!(matches!(
            events.as_slice(),
            [
                HarnessEvent::Notice { .. },
                HarnessEvent::TurnCompleted {
                    status: TurnStatus::Completed,
                    ..
                }
            ]
        ));
        assert!(parser.take_reconcile_request().is_none());
    }

    #[tokio::test]
    async fn a_steer_delivered_and_finished_while_disconnected_recovers_its_own_run() {
        for (outcome, status) in [
            ("succeeded", TurnStatus::Completed),
            ("failed", TurnStatus::Failed),
            ("interrupted", TurnStatus::Interrupted),
        ] {
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_send(100);
            parser.admission.begin("steer".into(), "tag".into());
            assert!(
                parser
                    .push_value(&own("session.execution.succeeded"))
                    .is_empty()
            );
            assert!(parser.held_inbox().is_some());
            let mut end = idle(outcome, 500);
            end["error"] = json!({"message":"run failed"});
            let history = vec![
                end,
                json!({"type":"assistant","id":"reply","content":[
                    {"type":"text","text":"new answer"},
                    {"type":"tool","id":"t","name":"bash","state":{
                        "status":"completed","metadata":{"output":"new result"}
                    }}
                ]}),
                json!({"type":"user","id":"steer"}),
                json!({"type":"idle","id":"previous","outcome":"succeeded"}),
                json!({"type":"assistant","content":[{"type":"text","text":"old answer"}]}),
            ];
            let ctx = idle_history(parser, history).await;
            let events = reconcile_now(&ctx).await.unwrap();
            assert!(
                matches!(events.as_slice(), [
                    HarnessEvent::SteerReceipt { steer_id, accepted: true },
                    HarnessEvent::TextDelta { text },
                    HarnessEvent::ToolCall { tool_call }, ..
                ] if steer_id == "tag" && text == "new answer"
                    && tool_call.output.as_deref() == Some("new result")),
                "{events:?}"
            );
            assert_eq!(ended(&events), [status]);
            assert_eq!(errors(&events).len(), usize::from(outcome == "failed"));
            let parser = lock(&ctx.parser);
            assert!(parser.turn_ended());
            assert!(parser.held_inbox().is_none());
        }
    }

    #[test]
    fn a_missing_receipt_for_the_held_execution_does_not_replay_its_reply() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        parser.admission.begin("steer".into(), "tag".into());
        let messages = [
            idle("succeeded", 500),
            json!({"type":"assistant","id":"reply","content":[{"type":"text","text":"once"}]}),
            json!({"type":"user","id":"steer"}),
        ];
        let end = history_end(&messages, None).unwrap();
        let events = parser.settle_from_history(&parser.turn_probe().unwrap(), &end);
        assert!(matches!(
            events.as_slice(),
            [HarnessEvent::TextDelta { .. }]
        ));
        assert!(matches!(
            parser.settle_inbox_history(&messages).as_slice(),
            [
                HarnessEvent::SteerReceipt { accepted: true, .. },
                HarnessEvent::TurnCompleted { .. }
            ]
        ));
    }

    /// t3code #39134: the end OpenCode sent while the stream was down is
    /// read back from history after the resubscribe, with the reply the
    /// stream never carried, and the reconnect itself raises nothing.
    #[tokio::test]
    async fn a_recovered_success_checks_the_inbox_even_after_the_parser_closed_the_turn() {
        let fake = fake(Arc::new(|path, nth| match path {
            "/api/event" => Reply::Events {
                events: vec![connected()],
                hold: true,
            },
            "/api/session/active" => Reply::Json(200, json!({"data":{}})),
            "/api/session/ses_own/inbox" if nth == 1 => page(vec![json!({"id":"waiting"})]),
            "/api/session/ses_own/message" => page(vec![
                idle("succeeded", 500),
                json!({"id":"delivered","type":"user","time":{"created":300}}),
            ]),
            _ => page(vec![]),
        }))
        .await;
        let mut running = follow(&fake.url, Some(100));
        {
            let mut parser = lock(&running.parser);
            parser.admission.begin("waiting".into(), "uncertain".into());
            parser
                .admission
                .begin("delivered".into(), "confirmed".into());
        }
        let events = collect(&mut running.rx, Duration::from_secs(5), is_end).await;
        assert!(
            matches!(events.as_slice(), [
            HarnessEvent::SteerReceipt { steer_id, accepted: true },
            HarnessEvent::TurnCompleted { status: TurnStatus::Completed, .. }
        ] if steer_id == "confirmed"),
            "{events:?}"
        );
        assert_eq!(
            lock(&fake.log)
                .iter()
                .filter(|p| p.ends_with("/inbox"))
                .count(),
            2
        );
        let mut parser = lock(&running.parser);
        assert!(parser.turn_ended());
        assert!(parser.take_reconcile_request().is_none());
    }

    #[tokio::test]
    async fn an_end_lost_in_a_reconnect_settles_from_history_without_an_error() {
        let since = now() - 1_000;
        let fake = fake(Arc::new(move |path, nth| match path {
            "/api/event" if nth == 1 => Reply::Events {
                events: vec![connected(), own("session.execution.started")],
                hold: false,
            },
            "/api/event" => Reply::Events { events: vec![connected()], hold: true },
            "/api/session/active" => Reply::Json(200, json!({ "data": {} })),
            "/api/session/ses_own/message" => page(vec![
                idle("succeeded", since + 500),
                json!({ "id": "msg_a", "type": "assistant", "time": { "created": since + 200 },
                        "content": [{ "type": "text", "text": "All done." }] }),
                json!({ "id": "msg_u", "type": "user", "time": { "created": since + 100 }, "text": "go" }),
            ]),
            "/api/session/ses_own/permission" => Reply::Json(200, json!({ "data": [] })),
            _ => Reply::Json(404, json!({})),
        }))
        .await;
        let mut running = follow(&fake.url, Some(since));
        let events = collect(&mut running.rx, Duration::from_secs(5), is_end).await;
        assert_eq!(ended(&events), [TurnStatus::Completed], "{events:?}");
        assert!(
            errors(&events).is_empty(),
            "a reconnect raises nothing: {events:?}"
        );
        assert!(
            events.iter().any(
                |event| matches!(event, HarnessEvent::TextDelta { text } if text == "All done.")
            )
        );
        assert!(lock(&running.parser).turn_probe().is_none());
    }

    #[tokio::test]
    async fn an_execution_still_active_on_reconnect_reads_its_missing_middle_before_its_live_end() {
        let since = now() - 1_000;
        let fake = fake(Arc::new(move |path, nth| match path {
            "/api/event" if nth == 1 => Reply::Events {
                events: vec![
                    connected(),
                    own("session.execution.started"),
                    ev(
                        "session.text.delta",
                        json!({"sessionID":OWN,"assistantMessageID":"a","delta":"one"}),
                    ),
                ],
                hold: false,
            },
            "/api/event" => Reply::Events {
                events: vec![
                    connected(),
                    ev(
                        "session.text.delta",
                        json!({"sessionID":OWN,"assistantMessageID":"a","delta":"three"}),
                    ),
                    own("session.execution.succeeded"),
                ],
                hold: true,
            },
            "/api/session/active" => Reply::Json(200, json!({"data":{"ses_own":{}}})),
            "/api/session/ses_own/message" if nth == 1 => Reply::Json(503, json!({})),
            "/api/session/ses_own/message" if nth == 2 => page(vec![]),
            "/api/session/ses_own/message" => page(vec![
                idle("succeeded", since + 500),
                json!({"id":"a","type":"assistant","time":{"created":since + 200},
                    "content":[{"type":"text","text":"one二three"}]}),
            ]),
            "/api/session/ses_own/permission" | "/api/session/ses_own/form" => {
                Reply::Json(200, json!({"data":[]}))
            }
            _ => Reply::Json(404, json!({})),
        }))
        .await;
        let mut running = follow(&fake.url, Some(since));
        let events = collect(&mut running.rx, Duration::from_secs(5), is_end).await;
        assert_eq!(ended(&events), [TurnStatus::Completed], "{events:?}");
        let text: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, ["one", "二three"]);
        assert_eq!(fake.count("/api/session/ses_own/message"), HISTORY_READS);
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HarnessEvent::Notice { .. }))
        );
    }

    #[tokio::test]
    async fn missing_history_warns_once_then_releases_the_live_end() {
        let fake = fake(Arc::new(|path, _| match path {
            "/api/event" => Reply::Events {
                events: vec![connected(), own("session.execution.succeeded")],
                hold: true,
            },
            "/api/session/active" => Reply::Json(200, json!({"data":{"ses_own":{}}})),
            "/api/session/ses_own/message" => Reply::Json(503, json!({})),
            _ => page(vec![]),
        }))
        .await;
        let mut running = follow(&fake.url, Some(100));
        let events = collect(&mut running.rx, Duration::from_secs(5), is_end).await;
        assert_eq!(fake.count("/api/session/ses_own/message"), HISTORY_READS);
        assert!(
            matches!(events.as_slice(), [
            HarnessEvent::Notice { message },
            HarnessEvent::TurnCompleted { status: TurnStatus::Completed, .. }
        ] if message.contains("may be missing")),
            "{events:?}"
        );
    }

    /// The session was handed over before its stream attached, and a turn
    /// started and ended before it did: the first subscription catches up
    /// and settles it from history.
    #[tokio::test]
    async fn a_turn_that_ended_before_the_first_subscription_settles() {
        let since = now() - 1_000;
        let fake = fake(Arc::new(move |path, _| match path {
            "/api/event" => Reply::Events {
                events: vec![connected()],
                hold: true,
            },
            "/api/session/active" => Reply::Json(200, json!({ "data": {} })),
            "/api/session/ses_own/message" => page(vec![
                idle("succeeded", since + 500),
                json!({ "id": "msg_a", "type": "assistant", "time": { "created": since + 200 },
                        "content": [{ "type": "text", "text": "Done early." }] }),
            ]),
            "/api/session/ses_own/permission" => Reply::Json(200, json!({ "data": [] })),
            _ => Reply::Json(404, json!({})),
        }))
        .await;
        let mut running = follow(&fake.url, Some(since));
        let events = collect(&mut running.rx, Duration::from_secs(5), is_end).await;
        assert_eq!(ended(&events), [TurnStatus::Completed], "{events:?}");
        assert_eq!(
            fake.count("/api/event"),
            1,
            "settled on the first subscription"
        );
        assert!(events.iter().any(
            |event| matches!(event, HarnessEvent::TextDelta { text } if text == "Done early.")
        ));
        assert!(lock(&running.parser).turn_probe().is_none());
    }

    /// A permission OpenCode asked during the gap is raised; one shown that
    /// OpenCode no longer has is withdrawn. A running session's turn stays
    /// open.
    #[tokio::test]
    async fn a_reconnect_raises_missed_permissions_and_withdraws_stale_ones() {
        let fake = fake(Arc::new(|path, nth| match path {
            "/api/event" if nth == 1 => Reply::Events {
                events: vec![
                    connected(),
                    own("session.execution.started"),
                    ev("permission.asked", json!({ "id": "per_old", "sessionID": OWN, "action": "shell", "resources": ["ls"] })),
                ],
                hold: false,
            },
            "/api/event" => Reply::Events { events: vec![connected()], hold: true },
            "/api/session/active" => {
                Reply::Json(200, json!({ "data": { OWN: { "type": "running" } } }))
            }
            "/api/session/ses_own/permission" => Reply::Json(200, json!({ "data": [
                { "id": "per_new", "sessionID": OWN, "action": "edit", "resources": ["a.rs"] },
            ] })),
            _ => Reply::Json(404, json!({})),
        }))
        .await;
        let mut running = follow(&fake.url, Some(now() - 1_000));
        let events = collect(&mut running.rx, Duration::from_secs(5), |event| {
            matches!(event, HarnessEvent::ApprovalWithdrawn { .. })
        })
        .await;
        // The first subscription's own catch-up may list `per_new` before
        // the stream's `per_old` arrives: the order is not the point.
        let mut asked: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ApprovalRequested { approval_id, .. } => Some(approval_id.as_str()),
                _ => None,
            })
            .collect();
        asked.sort_unstable();
        assert_eq!(asked, ["per_new", "per_old"], "{events:?}");
        assert!(events.iter().any(|event| matches!(
            event,
            HarnessEvent::ApprovalWithdrawn { approval_id } if approval_id == "per_old"
        )));
        assert!(ended(&events).is_empty());
        assert!(lock(&running.parser).turn_probe().is_some());
    }

    fn question(id: &str, hidden: bool) -> Value {
        json!({ "id": id, "sessionID": OWN, "title": "Questions", "fields": [
            { "key": "q0", "type": "string", "title": "Color", "hidden": hidden, "custom": true },
        ] })
    }

    #[tokio::test]
    async fn a_stalled_list_keeps_the_recovered_end_and_an_earlier_permission() {
        let waiting = Arc::new(tokio::sync::Notify::new());
        let started = waiting.clone();
        let server = fake(Arc::new(move |path, _| match path {
            "/api/session/active" => Reply::Json(200, json!({"data":{"ses_child":{}}})),
            "/api/session/ses_own/message" => page(vec![idle("succeeded", 200)]),
            "/api/session/ses_child/permission" => page(vec![json!({
                "id":"per_new", "sessionID":"ses_child", "action":"edit", "resources":["a.rs"]
            })]),
            "/api/session/ses_child/form" => {
                started.notify_one();
                Reply::Hang
            }
            _ => page(vec![]),
        }))
        .await;
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        let ctx = history_context(parser, &server);
        route_value(
            &ctx.parser,
            &ctx.subagents,
            &ev(
                "session.created",
                json!({"sessionID":"ses_child","parentID":OWN}),
            ),
        );
        let mut recovery = std::pin::pin!(reconcile(ctx, Duration::ZERO));
        tokio::select! {
            _ = waiting.notified() => {},
            _ = &mut recovery => panic!("the form list should still be pending"),
        }
        // Keep real time for the successful loopback requests, then let
        // the stalled list run out of time under the outer deadline.
        tokio::time::pause();
        let events = recovery.await;
        assert_eq!(ended(&events), [TurnStatus::Completed]);
        assert!(events.iter().any(|event| matches!(event,
            HarnessEvent::ApprovalRequested { approval_id, .. } if approval_id == "per_new"
        )));
    }

    #[tokio::test]
    async fn a_stalled_permission_does_not_hide_parent_or_child_questions() {
        let server = fake(Arc::new(|path, _| match path {
            "/api/session/active" => Reply::Json(200, json!({"data":{OWN:{}, "ses_child":{}}})),
            "/api/session/ses_own/permission" => Reply::Hang,
            "/api/session/ses_own/form" => page(vec![question("frm_own", false)]),
            "/api/session/ses_child/form" => {
                let mut form = question("frm_child", false);
                form["sessionID"] = json!("ses_child");
                page(vec![form])
            }
            _ => page(vec![]),
        }))
        .await;
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        let ctx = history_context(parser, &server);
        route_value(
            &ctx.parser,
            &ctx.subagents,
            &ev(
                "session.created",
                json!({"sessionID":"ses_child","parentID":OWN}),
            ),
        );
        let deadline = tokio::time::Instant::now() + Duration::from_secs(1);
        let events = reconcile_once(&ctx, deadline).await.unwrap();
        assert_eq!(server.count("/api/session/ses_own/permission"), 1);
        let questions: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ApprovalRequested { approval_id, .. } => Some(approval_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(questions, ["frm_own", "frm_child"]);
    }

    #[tokio::test]
    async fn reconnect_retries_the_missing_lists_for_parent_and_child() {
        let server = fake(Arc::new(|path, nth| match path {
            "/api/session/active" => Reply::Json(200, json!({"data":{OWN:{}, "ses_child":{}}})),
            "/api/session/ses_own/permission" | "/api/session/ses_child/form" if nth == 1 => {
                Reply::Json(503, json!({}))
            }
            "/api/session/ses_own/permission" => page(vec![
                json!({"id":"per_new","sessionID":OWN,"action":"edit","resources":["a.rs"]}),
            ]),
            "/api/session/ses_child/form" => {
                let mut form = question("frm_new", false);
                form["sessionID"] = json!("ses_child");
                page(vec![form])
            }
            "/api/session/ses_own/form" => Reply::Json(503, json!({})),
            _ => page(vec![]),
        }))
        .await;
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        let ctx = history_context(parser, &server);
        route_value(
            &ctx.parser,
            &ctx.subagents,
            &ev(
                "session.created",
                json!({"sessionID":"ses_child","parentID":OWN}),
            ),
        );
        let events = reconcile_now(&ctx).await.unwrap();
        let asks: Vec<_> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ApprovalRequested {
                    approval_id,
                    native_subagent,
                    ..
                } => Some((approval_id.as_str(), native_subagent.as_deref())),
                _ => None,
            })
            .collect();
        assert_eq!(asks, [("per_new", None), ("frm_new", Some("ses_child"))]);
        assert_eq!(server.count("/api/session/ses_own/form"), 3);
        assert_eq!(server.count("/api/session/ses_child/permission"), 1);
    }

    /// A question OpenCode asked during the gap is raised; one shown that it
    /// no longer has is withdrawn. A failed permission list beside it
    /// withdraws no permission.
    #[tokio::test]
    async fn a_reconnect_raises_missed_questions_and_withdraws_stale_ones() {
        let fake = fake(Arc::new(|path, nth| match path {
            "/api/event" if nth == 1 => Reply::Events {
                events: vec![
                    connected(),
                    own("session.execution.started"),
                    ev("permission.asked", json!({ "id": "per_1", "sessionID": OWN, "action": "shell", "resources": ["ls"] })),
                    ev("form.created", json!({ "form": question("frm_old", false) })),
                ],
                hold: false,
            },
            "/api/event" => Reply::Events { events: vec![connected()], hold: true },
            "/api/session/active" => {
                Reply::Json(200, json!({ "data": { OWN: { "type": "running" } } }))
            }
            "/api/session/ses_own/form" => {
                Reply::Json(200, json!({ "data": [question("frm_new", false)] }))
            }
            _ => Reply::Json(404, json!({})),
        }))
        .await;
        let mut running = follow(&fake.url, Some(now() - 1_000));
        let events = collect(&mut running.rx, Duration::from_secs(5), |event| {
            matches!(event, HarnessEvent::ApprovalWithdrawn { .. })
        })
        .await;
        let mut asked: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ApprovalRequested { approval_id, .. } => Some(approval_id.as_str()),
                _ => None,
            })
            .collect();
        asked.sort_unstable();
        assert_eq!(asked, ["frm_new", "frm_old", "per_1"], "{events:?}");
        let withdrawn: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ApprovalWithdrawn { approval_id } => Some(approval_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(withdrawn, ["frm_old"]);
        assert!(lock(&running.parser).form("frm_new").is_some());
        assert!(lock(&running.parser).form("frm_old").is_none());
    }

    /// A question rein cannot show is cancelled with the reason and the person
    /// is told: OpenCode would wait for it forever. A failed cancel is tried
    /// again.
    #[tokio::test]
    async fn a_question_rein_cannot_show_is_cancelled() {
        let fake = fake(Arc::new(|path, nth| match path {
            "/api/event" => Reply::Events {
                events: vec![
                    connected(),
                    own("session.execution.started"),
                    ev("form.created", json!({ "form": question("frm_1", true) })),
                ],
                hold: true,
            },
            "/api/session/ses_own/form/frm_1" if nth == 1 => Reply::Json(500, json!({})),
            "/api/session/ses_own/form/frm_1" => Reply::Json(200, json!({})),
            "/api/session/active" => {
                Reply::Json(200, json!({ "data": { OWN: { "type": "running" } } }))
            }
            _ => Reply::Json(404, json!({})),
        }))
        .await;
        let mut running = follow_with(&fake.url, Some(now() - 1_000), patient());
        let events = collect(&mut running.rx, Duration::from_secs(5), is_notice).await;
        assert_eq!(notices(&events).len(), 1, "{events:?}");
        assert!(notices(&events)[0].contains("a hidden field"), "{events:?}");
        assert!(notices(&events)[0].contains("was dismissed"), "{events:?}");
        assert!(
            !events
                .iter()
                .any(|event| matches!(event, HarnessEvent::ApprovalRequested { .. }))
        );
        // It is said only once OpenCode took the cancel.
        assert_eq!(fake.count(CANCEL), 2);
        assert!(lock(&running.parser).declining().is_empty());
    }

    /// How a cancel of `frm_1` starts in the fake's log.
    const CANCEL: &str = "/api/session/ses_own/form/frm_1?message=";

    /// A stream that is not taken for stuck within a test.
    fn patient() -> StreamTiming {
        StreamTiming {
            silence: Duration::from_secs(10),
            ..timing()
        }
    }

    fn is_notice(event: &HarnessEvent) -> bool {
        matches!(event, HarnessEvent::Notice { .. })
    }

    fn notices(events: &[HarnessEvent]) -> Vec<&str> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Notice { message } => Some(message.as_str()),
                _ => None,
            })
            .collect()
    }

    /// OpenCode with `frm_1` open, which rein cannot show. The stream breaks
    /// once, `cancel` answers each cancel by its number, and the session's
    /// list names the form while `open` says so.
    async fn with_a_hidden_question(
        cancel: impl Fn(usize) -> Reply + Send + Sync + 'static,
        open: Arc<AtomicBool>,
    ) -> Fake {
        fake(Arc::new(move |path, nth| match path {
            "/api/event" => Reply::Events {
                events: vec![
                    connected(),
                    own("session.execution.started"),
                    ev("form.created", json!({ "form": question("frm_1", true) })),
                ],
                hold: nth > 1,
            },
            "/api/session/ses_own/form/frm_1" => cancel(nth),
            "/api/session/ses_own/form" if open.load(Ordering::SeqCst) => {
                Reply::Json(200, json!({ "data": [question("frm_1", true)] }))
            }
            "/api/session/ses_own/form" => Reply::Json(200, json!({ "data": [] })),
            "/api/session/active" => {
                Reply::Json(200, json!({ "data": { OWN: { "type": "running" } } }))
            }
            _ => Reply::Json(404, json!({})),
        }))
        .await
    }

    /// A server that refuses every early cancel: the person hears that
    /// OpenCode waits, the same form named again starts no second round, and
    /// "dismissed" is said once it is.
    #[tokio::test]
    async fn a_question_that_cannot_be_dismissed_yet_is_tried_until_it_is() {
        for refusal in [503, 429, 400] {
            let fake = with_a_hidden_question(
                move |nth| Reply::Json(if nth <= 5 { refusal } else { 200 }, json!({})),
                Arc::new(AtomicBool::new(true)),
            )
            .await;
            let mut running = follow_with(&fake.url, Some(now() - 1_000), patient());
            let mut events = collect(&mut running.rx, Duration::from_secs(5), is_notice).await;
            let said = notices(&events).concat();
            assert!(said.contains("waits for an answer"), "{refusal}: {said}");
            assert!(said.contains(&refusal.to_string()), "{refusal}: {said}");
            assert!(said.contains("Stop the turn"), "{refusal}: {said}");
            assert!(!lock(&running.parser).declining().is_empty());

            events = collect(&mut running.rx, Duration::from_secs(5), is_notice).await;
            let said = notices(&events).concat();
            assert!(said.contains("was dismissed"), "{refusal}: {said}");
            assert_eq!(fake.count(CANCEL), 6, "{refusal}: one round, not two");
            assert!(ended(&events).is_empty());
            assert!(lock(&running.parser).declining().is_empty());
        }
    }

    /// A cancel whose answer was lost landed when the form is gone after it.
    #[tokio::test]
    async fn a_cancel_whose_answer_was_lost_is_known_once_the_question_is_gone() {
        let open = Arc::new(AtomicBool::new(true));
        let seen = open.clone();
        let fake = with_a_hidden_question(
            move |nth| {
                seen.store(false, Ordering::SeqCst);
                if nth == 1 {
                    Reply::Close
                } else {
                    Reply::Json(404, json!({}))
                }
            },
            open,
        )
        .await;
        let mut running = follow_with(&fake.url, Some(now() - 1_000), patient());
        let events = collect(&mut running.rx, Duration::from_secs(5), is_notice).await;
        let said = notices(&events).concat();
        assert!(said.contains("was dismissed"), "{events:?}");
        assert!(fake.count(CANCEL) <= 2);
    }

    /// A question OpenCode dropped by itself was not dismissed by rein.
    #[tokio::test]
    async fn a_question_that_went_by_itself_is_not_said_to_be_dismissed() {
        let open = Arc::new(AtomicBool::new(true));
        let seen = open.clone();
        let fake = with_a_hidden_question(
            move |_| {
                seen.store(false, Ordering::SeqCst);
                Reply::Json(400, json!({}))
            },
            open,
        )
        .await;
        let mut running = follow_with(&fake.url, Some(now() - 1_000), patient());
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while fake.count(CANCEL) == 0 || !lock(&running.parser).declining().is_empty() {
            assert!(tokio::time::Instant::now() < deadline, "it is let go");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let events = collect(&mut running.rx, Duration::from_millis(200), is_notice).await;
        assert!(notices(&events).is_empty(), "{events:?}");
        assert_eq!(fake.count(CANCEL), 1);
    }

    /// Stopping the turn ends the question, and with it the cancels.
    #[tokio::test]
    async fn a_stopped_turn_ends_the_cancels_of_its_question() {
        let fake = with_a_hidden_question(
            |_| Reply::Json(503, json!({})),
            Arc::new(AtomicBool::new(true)),
        )
        .await;
        let mut running = follow_with(&fake.url, Some(now() - 1_000), patient());
        collect(&mut running.rx, Duration::from_secs(5), is_notice).await;
        lock(&running.parser).push_value(&own("session.execution.interrupted"));
        assert!(lock(&running.parser).declining().is_empty());
        // The attempt that was out may still arrive.
        tokio::time::sleep(Duration::from_millis(100)).await;
        let sent = fake.count(CANCEL);
        let events = collect(&mut running.rx, Duration::from_millis(900), is_notice).await;
        assert_eq!(fake.count(CANCEL), sent);
        assert!(notices(&events).is_empty(), "{events:?}");
    }

    /// Two failed subscriptions are a blip, not a failure.
    #[tokio::test]
    async fn failed_resubscribes_below_the_limit_stay_quiet() {
        let fake = fake(Arc::new(|path, nth| match path {
            "/api/event" if nth <= 2 => Reply::Json(503, json!({})),
            "/api/event" => Reply::Events {
                events: vec![connected()],
                hold: true,
            },
            _ => Reply::Json(404, json!({})),
        }))
        .await;
        // A long silence limit: the held stream is not dropped and counted
        // again while the test looks, however loaded the machine is.
        let quiet = StreamTiming {
            silence: Duration::from_secs(30),
            ..timing()
        };
        let mut running = follow_with(&fake.url, None, quiet);
        tokio::time::timeout(Duration::from_secs(5), &mut running.subscribed)
            .await
            .expect("the stream starts")
            .unwrap();
        let events = collect(&mut running.rx, Duration::from_millis(200), |_| false).await;
        assert!(errors(&events).is_empty(), "{events:?}");
        assert_eq!(fake.count("/api/event"), 3);
    }

    /// An outage is reported once, when it reaches the limit, however long
    /// it lasts.
    #[tokio::test]
    async fn a_lasting_outage_is_reported_once() {
        let fake = fake(Arc::new(|_, _| Reply::Json(503, json!({})))).await;
        let mut running = follow(&fake.url, None);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while fake.count("/api/event") < 6 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let events = collect(&mut running.rx, Duration::from_millis(100), |_| false).await;
        let errors = errors(&events);
        assert_eq!(errors.len(), 1, "{events:?}");
        assert!(errors[0].0.contains("503") && errors[0].1, "{errors:?}");
    }

    /// A refused subscription will not fix itself: it is reported at once.
    #[tokio::test]
    async fn a_refused_subscription_is_reported_at_once() {
        let fake = fake(Arc::new(|_, _| Reply::Json(401, json!({})))).await;
        // A long first retry: the count is read before any retry, however
        // loaded the machine is.
        let slow_retry = StreamTiming {
            retry: Duration::from_secs(30),
            retry_max: Duration::from_secs(30),
            ..timing()
        };
        let mut running = follow_with(&fake.url, None, slow_retry);
        let events = collect(&mut running.rx, Duration::from_secs(5), |event| {
            matches!(event, HarnessEvent::Error { .. })
        })
        .await;
        assert_eq!(fake.count("/api/event"), 1);
        let errors = errors(&events);
        assert!(errors[0].0.contains("401") && !errors[0].1, "{errors:?}");
    }

    /// t3code #30201: a server that takes the connection but never answers
    /// is given up on and subscribed again.
    #[tokio::test]
    async fn a_subscription_without_headers_is_retried() {
        let fake = fake(Arc::new(|path, nth| match path {
            "/api/event" if nth == 1 => Reply::Hang,
            "/api/event" => Reply::Events {
                events: vec![connected()],
                hold: true,
            },
            _ => Reply::Json(404, json!({})),
        }))
        .await;
        let mut running = follow(&fake.url, None);
        tokio::time::timeout(Duration::from_secs(3), &mut running.subscribed)
            .await
            .expect("resubscribed past the header deadline")
            .unwrap();
        assert_eq!(fake.count("/api/event"), 2);
    }

    /// A stream with no heartbeat for the silence limit is stuck: it is
    /// dropped and subscribed again.
    #[tokio::test]
    async fn a_silent_stream_is_resubscribed() {
        let fake = fake(Arc::new(|path, _| match path {
            "/api/event" => Reply::Events {
                events: vec![connected()],
                hold: true,
            },
            "/api/session/active" => Reply::Json(200, json!({ "data": {} })),
            _ => Reply::Json(404, json!({})),
        }))
        .await;
        let _running = follow(&fake.url, None);
        let deadline = tokio::time::Instant::now() + Duration::from_secs(3);
        while fake.count("/api/event") < 2 && tokio::time::Instant::now() < deadline {
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        assert!(
            fake.count("/api/event") >= 2,
            "the silent stream was replaced"
        );
    }

    /// Idle after a started execution whose end never came: the end is read
    /// from history.
    #[tokio::test]
    async fn idle_without_an_end_settles_from_history() {
        let since = now() - 1_000;
        let fake = fake(Arc::new(move |path, _| match path {
            "/api/event" => Reply::Events {
                events: vec![
                    connected(),
                    own("session.execution.started"),
                    own("session.idle"),
                ],
                hold: true,
            },
            "/api/session/active" => Reply::Json(200, json!({ "data": {} })),
            "/api/session/ses_own/message" => page(vec![json!({
                "id": "msg_idle", "type": "idle", "time": { "created": since + 500 },
                "outcome": "failed", "error": { "message": "provider overloaded", "status": 529 },
            })]),
            "/api/session/ses_own/permission" => Reply::Json(200, json!({ "data": [] })),
            _ => Reply::Json(404, json!({})),
        }))
        .await;
        let mut running = follow(&fake.url, Some(since));
        let events = collect(&mut running.rx, Duration::from_secs(5), is_end).await;
        assert_eq!(ended(&events), [TurnStatus::Failed], "{events:?}");
        assert!(errors(&events)[0].0.contains("provider overloaded"));
    }

    #[tokio::test]
    async fn a_failed_status_read_retries_only_for_the_open_turn() {
        for failures in [1, 3] {
            let server = fake(Arc::new(move |path, nth| match path {
                "/api/session/active" if nth <= failures => Reply::Json(503, json!({})),
                "/api/session/active" => Reply::Json(200, json!({"data":{}})),
                "/api/session/ses_own/message" => page(vec![idle("succeeded", 200)]),
                _ => page(vec![]),
            }))
            .await;
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_send(100);
            let ctx = history_context(parser, &server);
            let events = reconcile(ctx, Duration::ZERO).await;
            assert_eq!(server.count("/api/session/active"), (failures + 1).min(3));
            if failures == 1 {
                assert_eq!(ended(&events), [TurnStatus::Completed]);
            } else {
                assert!(events.is_empty());
            }
        }
    }

    /// The live start invalidates the subscription's old probe. Only the
    /// current execution should spend a full history budget on an old end.
    #[tokio::test]
    async fn an_older_end_in_history_does_not_settle_the_turn() {
        let server = fake(Arc::new(|path, _| match path {
            "/api/session/active" => Reply::Json(200, json!({"data":{}})),
            "/api/session/ses_own/message" => page(vec![idle("succeeded", 50)]),
            _ => page(vec![]),
        }))
        .await;
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        let old = parser.turn_probe().unwrap();
        parser.push_value(&own("session.execution.started"));
        parser.push_value(&own("session.idle"));
        assert_eq!(parser.take_reconcile_request(), Some(1));
        let current = parser.turn_probe().unwrap();
        let ctx = history_context(parser, &server);
        assert!(ctx.turn_history(OWN, &old, None).await.unwrap().is_none());
        assert_eq!(server.count("/api/session/ses_own/message"), 0);
        let events = reconcile_now(&ctx).await.unwrap();
        assert_eq!(server.count("/api/session/ses_own/message"), HISTORY_READS);
        assert!(ended(&events).is_empty(), "{events:?}");
        assert_eq!(lock(&ctx.parser).turn_probe(), Some(current));
    }

    #[tokio::test]
    async fn idle_history_blocks_steering_only_until_the_read_is_abandoned() {
        let reading = Arc::new(tokio::sync::Notify::new());
        let notify = reading.clone();
        let server = fake(Arc::new(move |path, _| match path {
            "/api/session/active" => Reply::Json(200, json!({"data":{}})),
            "/api/session/ses_own/message" => {
                notify.notify_one();
                Reply::Hang
            }
            _ => page(vec![]),
        }))
        .await;
        for missing_receipt in [false, true] {
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_send(100);
            if missing_receipt {
                parser.admission.begin("steer".into(), "tag".into());
                parser.push_value(&own("session.execution.succeeded"));
                assert!(parser.held_inbox().is_some());
            }
            let ctx = history_context(parser, &server);
            let mut read = Box::pin(reconcile_now(&ctx));
            tokio::select! {
                _ = reading.notified() => {},
                _ = &mut read => panic!("expected a pending history read"),
            }
            assert!(lock(&ctx.parser).turn_ended());
            drop(read);
            assert!(!lock(&ctx.parser).turn_ended());
        }
    }

    #[tokio::test]
    async fn unreadable_child_history_does_not_discard_the_parent_end() {
        let server = fake(Arc::new(|path, _| match path {
            "/api/session/active" => Reply::Json(200, json!({"data":{}})),
            "/api/session/ses_own/message" => page(vec![idle("succeeded", 200)]),
            "/api/session/ses_child/message" => Reply::Json(503, json!({})),
            _ => page(vec![]),
        }))
        .await;
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        let ctx = history_context(parser, &server);
        route_value(
            &ctx.parser,
            &ctx.subagents,
            &ev(
                "session.created",
                json!({"sessionID":"ses_child","parentID":OWN}),
            ),
        );
        let events = reconcile_now(&ctx).await.unwrap();
        assert_eq!(ended(&events), [TurnStatus::Completed]);
        assert_eq!(server.count("/api/session/ses_child/message"), 3);
        assert_eq!(server.count("/api/session/ses_own/message"), 1);
    }

    /// A subagent whose end was lost is finished from its own history.
    #[tokio::test]
    async fn a_subagents_lost_end_is_read_from_its_history() {
        const CHILD: &str = "ses_child";
        let fake = fake(Arc::new(|path, nth| match path {
            "/api/event" if nth == 1 => Reply::Events {
                events: vec![
                    connected(),
                    ev(
                        "session.created",
                        json!({ "sessionID": CHILD, "parentID": OWN }),
                    ),
                ],
                hold: false,
            },
            "/api/event" => Reply::Events {
                events: vec![connected()],
                hold: true,
            },
            "/api/session/active" => Reply::Json(200, json!({ "data": {} })),
            "/api/session/ses_child/message" => page(vec![idle("succeeded", now())]),
            "/api/session/ses_own/permission" => Reply::Json(200, json!({ "data": [] })),
            _ => Reply::Json(404, json!({})),
        }))
        .await;
        let mut running = follow(&fake.url, None);
        let events = collect(&mut running.rx, Duration::from_secs(5), |event| {
            matches!(event, HarnessEvent::NativeSubagent { subagent }
                if subagent.status == NativeSubagentStatus::Completed)
        })
        .await;
        assert!(
            events.iter().any(
                |event| matches!(event, HarnessEvent::NativeSubagent { subagent }
                if subagent.task_id == CHILD && subagent.status == NativeSubagentStatus::Completed)
            ),
            "{events:?}"
        );
    }

    #[test]
    fn history_only_appends_the_verified_tail_and_finishes_open_tools_once() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        let probe = parser.turn_probe().unwrap();
        let event = |kind: &str, data: Value| json!({"type":kind, "data":data});
        let first = json!({"assistantMessageID":"a","ordinal":0,"delta":""});
        assert!(
            parser
                .push_value(&event("session.text.delta", first))
                .is_empty()
        );
        let ended = event(
            "session.text.ended",
            json!({"assistantMessageID":"a","ordinal":0,"text":"one"}),
        );
        assert!(
            matches!(parser.push_value(&ended).as_slice(), [HarnessEvent::TextDelta { text }] if text == "one")
        );
        assert!(parser.push_value(&ended).is_empty());
        let delta = event(
            "session.text.delta",
            json!({"assistantMessageID":"a","ordinal":1,"delta":"二"}),
        );
        parser.push_value(&delta);
        for id in ["abort", "fail", "ok"] {
            parser.push_value(&event(
                "session.tool.input.started",
                json!({"id":id,"name":"webfetch"}),
            ));
            parser.push_value(&event("session.tool.called", json!({"id":id})));
        }
        parser.push_value(&event("session.tool.success", json!({"id":"ok"})));
        let end = history_end(&[
            idle("succeeded", 300),
            json!({"id":"b","type":"assistant","time":{"created":250},"content":[{"type":"text","text":"four"}]}),
            json!({"id":"a","type":"assistant","time":{"created":200},"content":[
                {"type":"text","text":"one"},{"type":"reasoning"},{"type":"text","text":"二🚀"},
                {"type":"tool","id":"ok","state":{"status":"completed"}},
                {"type":"tool","id":"abort","state":{"status":"error","error":{"type":"aborted","message":"cancelled"}}},
                {"type":"tool","id":"fail","state":{"status":"error","error":{"type":"other","message":"aborted"}}}
            ]}),
        ], Some(100)).unwrap();
        let events = parser.settle_from_history(&probe, &end);
        assert!(
            matches!(events.as_slice(), [
            HarnessEvent::TextDelta { text: tail },
            HarnessEvent::ToolCall { tool_call: abort },
            HarnessEvent::ToolCall { tool_call: fail },
            HarnessEvent::TextDelta { text: next },
            HarnessEvent::TurnCompleted { .. }
        ] if tail == "🚀" && next == "\n\nfour" && abort.name == "webfetch"
            && abort.output.as_deref() == Some("Interrupted: cancelled")
            && abort.status == rein_protocol::ToolCallStatus::Completed
            && fail.status == rein_protocol::ToolCallStatus::Failed),
            "{events:?}"
        );
        assert!(parser.settle_from_history(&probe, &end).is_empty());
        assert!(parser.push_value(&delta).is_empty());
        parser.begin_send(400);
        assert!(
            parser
                .push_value(
                    &json!({"type":"session.text.ended","created":250,"data":{"text":"late"}})
                )
                .is_empty()
        );
        assert!(
            parser.push_value(&delta).is_empty(),
            "the message belonged to the previous turn"
        );
        let current = event(
            "session.text.delta",
            json!({"assistantMessageID":"c","delta":"new"}),
        );
        assert_eq!(parser.push_value(&current).len(), 1);
        let live = parser.push_value(&event(
            "session.tool.failed",
            json!({"id":"abort","error":{"type":"aborted"}}),
        ));
        assert!(
            matches!(live.as_slice(), [HarnessEvent::ToolCall{tool_call}] if tool_call.output.as_deref() == Some("Interrupted"))
        );
    }

    fn saved_blocks(id: &str, blocks: &[&str]) -> HistoryEnd {
        let content: Vec<_> = blocks
            .iter()
            .map(|text| json!({"type":"text", "text":text}))
            .collect();
        let reply = json!({
            "id":id, "type":"assistant", "time":{"created":200}, "content":content
        });
        history_end(&[idle("succeeded", 300), reply], Some(100)).unwrap()
    }

    #[test]
    fn a_delayed_execution_after_recovery_cannot_end_the_next_send() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        let end = saved_blocks("a", &["done"]);
        let events = parser.settle_from_history(&parser.turn_probe().unwrap(), &end);
        assert_eq!(ended(&events), [TurnStatus::Completed]);

        parser.begin_send(400);
        let probe = parser.turn_probe().unwrap();
        for kind in ["started", "succeeded", "failed", "interrupted"] {
            let late = json!({"type":format!("session.execution.{kind}"), "created":300, "data":{"sessionID":OWN}});
            assert!(parser.push_value(&late).is_empty());
            assert_eq!(parser.turn_probe().unwrap().generation, probe.generation);
        }
        assert!(parser.checking_end());
        // A status read from before those late events cannot apply them.
        assert!(parser.confirm_status(&probe, false).is_empty());
        let checking = parser.turn_probe().unwrap();
        assert!(parser.confirm_status(&checking, true).is_empty());
        assert!(!parser.turn_ended());
        assert!(parser.confirm_status(&checking, false).is_empty());
        parser.push_value(&own("session.execution.started"));
        parser.push_value(&own("session.execution.succeeded"));
        let current = parser.turn_probe().unwrap();
        assert!(parser.confirm_status(&checking, false).is_empty());
        assert_eq!(
            ended(&parser.confirm_status(&current, false)),
            [TurnStatus::Completed]
        );
    }

    #[test]
    fn an_unknown_idle_result_stops_after_three_reads_and_keeps_the_reply() {
        for outcome in [Value::Null, json!("other")] {
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_send(100);
            parser.push_value(&json!({"type":"session.execution.succeeded","created":50,"data":{"sessionID":OWN}}));
            let probe = parser.turn_probe().unwrap();
            let mut idle = idle("", 300);
            idle["outcome"] = outcome;
            let end = history_end(
                &[
                    idle,
                    json!({"type":"assistant","time":{"created":200},
                "content":[{"type":"text","text":"kept"}]}),
                ],
                Some(100),
            )
            .unwrap();
            for _ in 0..2 {
                assert!(parser.settle_from_history(&probe, &end).is_empty());
                assert!(parser.take_reconcile_request().is_some());
            }
            let events = parser.settle_from_history(&probe, &end);
            assert_eq!(ended(&events), [TurnStatus::Failed]);
            assert!(
                events
                    .iter()
                    .any(|e| matches!(e, HarnessEvent::TextDelta { text } if text == "kept"))
            );
            assert!(!parser.checking_end());
        }
    }

    #[test]
    fn an_unverifiable_end_does_not_leave_the_thread_running_forever() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        let ambiguous =
            json!({"type":"session.execution.succeeded","created":100,"data":{"sessionID":OWN}});
        assert!(parser.push_value(&ambiguous).is_empty());
        let probe = parser.turn_probe().unwrap();
        assert!(parser.status_failed(&probe).is_empty());
        assert!(parser.status_failed(&probe).is_empty());
        assert_eq!(ended(&parser.status_failed(&probe)), [TurnStatus::Failed]);
        assert!(parser.turn_probe().is_none());
    }

    #[test]
    fn a_status_reply_never_settles_a_new_post_or_a_different_end() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        let end = |kind: &str| {
            json!({"type":format!("session.execution.{kind}"),
            "created":100,"data":{"sessionID":OWN}})
        };
        parser.push_value(&end("failed"));
        let old = parser.turn_probe().unwrap();
        parser.begin_post(100, None);
        assert!(parser.awaiting_post());
        parser.push_value(&end("interrupted"));
        let first = parser.turn_probe().unwrap();
        assert!(parser.confirm_status(&first, false).is_empty());
        parser.posted();
        assert!(parser.confirm_status(&old, false).is_empty());
        parser.push_value(&end("succeeded"));
        let current = parser.turn_probe().unwrap();
        assert!(parser.confirm_status(&first, false).is_empty());
        assert_eq!(
            ended(&parser.confirm_status(&current, false)),
            [TurnStatus::Completed]
        );
    }

    #[test]
    fn durable_order_and_message_identity_outlive_the_clock() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(500);
        let durable = |kind, seq: u64| {
            json!({
                "type":kind, "data":{"sessionID":OWN}, "created":100,
                "durable":{"aggregateID":OWN,"seq":seq}
            })
        };
        parser.push_value(&durable("session.execution.started", 20));
        let text = |id: &str| {
            json!({"type":"session.text.delta", "created":100,
            "data":{"assistantMessageID":id,"delta":"hello"}})
        };
        assert_eq!(parser.push_value(&text("a")).len(), 1);
        assert!(
            parser
                .push_value(&durable("session.execution.succeeded", 19))
                .is_empty()
        );
        assert_eq!(
            ended(&parser.push_value(&durable("session.execution.succeeded", 21))),
            [TurnStatus::Completed]
        );
        parser.begin_send(100);
        parser.push_value(&durable("session.execution.started", 23));
        assert!(parser.push_value(&text("a")).is_empty());
        assert!(
            parser
                .push_value(&durable("session.execution.succeeded", 21))
                .is_empty()
        );
        assert_eq!(parser.push_value(&text("b")).len(), 1);
        assert_eq!(
            ended(&parser.push_value(&durable("session.execution.succeeded", 24))),
            [TurnStatus::Completed]
        );
    }

    #[tokio::test]
    async fn a_busy_execution_still_recovers_an_approval_after_an_ambiguous_end() {
        let fake = fake(Arc::new(|path, nth| match path {
            "/api/event" => Reply::Events {
                events: vec![connected(), own("session.execution.started"),
                    json!({"type":"session.execution.succeeded","created":50,"data":{"sessionID":OWN}})],
                hold: true,
            },
            "/api/session/active" => Reply::Json(200, json!({"data":{OWN:{"type":"running"}}})),
            "/api/session/ses_own/permission" if nth > 1 => Reply::Json(200, json!({"data":[
                {"id":"missed", "sessionID":OWN, "action":"edit", "resources":["a.rs"]}
            ]})),
            _ => Reply::Json(200, json!({"data":[]})),
        })).await;
        let mut running = follow_with(
            &fake.url,
            Some(100),
            StreamTiming {
                silence: Duration::from_secs(30),
                ..timing()
            },
        );
        let approved = |event: &HarnessEvent| {
            matches!(event,
            HarnessEvent::ApprovalRequested { approval_id, .. } if approval_id == "missed")
        };
        let events = collect(&mut running.rx, Duration::from_secs(5), approved).await;
        assert!(events.iter().any(approved), "{events:?}");
        assert!(ended(&events).is_empty());
    }

    #[test]
    fn busy_checks_back_off_until_a_fresh_end() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        let end = json!({"type":"session.execution.failed","created":50,"data":{"sessionID":OWN}});
        parser.push_value(&end);
        let probe = parser.turn_probe().unwrap();
        for delay in [1, 2, 4, 8, 16, 16] {
            assert_eq!(parser.take_reconcile_request(), Some(delay));
            assert!(parser.confirm_status(&probe, true).is_empty());
        }
        parser.push_value(&end);
        assert_eq!(parser.take_reconcile_request(), Some(1));
    }

    #[tokio::test]
    async fn an_ambiguous_end_checks_status_and_recovers_a_reply_after_clock_rollback() {
        let fake = fake(Arc::new(|path, _| match path {
            "/api/event" => Reply::Events {
                events: vec![connected(), own("session.execution.started"),
                    ev("session.text.delta", json!({"sessionID":OWN,"assistantMessageID":"a","delta":"one"})),
                    json!({"type":"session.execution.succeeded","created":50,"data":{"sessionID":OWN}})],
                hold: true,
            },
            "/api/session/active" => Reply::Json(200, json!({"data":{}})),
            "/api/session/ses_own/message" => page(vec![idle("succeeded", 50),
                json!({"type":"assistant","id":"a","time":{"created":25},
                    "content":[{"type":"text","text":"one two"}]})]),
            _ => Reply::Json(200, json!({"data":[]})),
        })).await;
        let mut running = follow(&fake.url, Some(100));
        let events = collect(&mut running.rx, Duration::from_secs(5), is_end).await;
        assert_eq!(ended(&events), [TurnStatus::Completed]);
        assert!(
            events
                .iter()
                .any(|e| matches!(e, HarnessEvent::TextDelta{text} if text == " two"))
        );
        assert!(fake.count("/api/session/active") >= 2);
    }

    #[test]
    fn overlapping_blocks_keep_live_deltas_in_arrival_order() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        for (ordinal, delta) in [(0, "one"), (1, "two"), (0, "three")] {
            let events = parser.push_value(&json!({
                "type":"session.text.delta",
                "data":{"assistantMessageID":"a", "ordinal":ordinal, "delta":delta}
            }));
            assert!(
                matches!(events.as_slice(), [HarnessEvent::TextDelta { text }] if text == delta)
            );
        }
        let end = saved_blocks("a", &["onethree", "two"]);
        assert!(matches!(
            parser
                .settle_from_history(&parser.turn_probe().unwrap(), &end)
                .as_slice(),
            [HarnessEvent::TurnCompleted { .. }]
        ));
    }

    #[test]
    fn a_block_that_started_during_a_gap_recovers_its_beginning() {
        for started in [false, true] {
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_send(100);
            let probe = parser.reconnected().unwrap();
            if started {
                parser.push_value(&own("session.text.started"));
            }
            let events = parser.push_value(&json!({
                "type":"session.text.delta","data":{"assistantMessageID":"a","delta":"end"}
            }));
            assert_eq!(
                events
                    .iter()
                    .any(|e| matches!(e, HarnessEvent::TextDelta { .. })),
                started
            );
            let events = parser.settle_from_history(&probe, &saved_blocks("a", &["start and end"]));
            if started {
                assert!(matches!(
                    events.as_slice(),
                    [HarnessEvent::TurnCompleted { .. }]
                ));
            } else {
                assert!(
                    matches!(events.as_slice(), [HarnessEvent::TextDelta { text }, HarnessEvent::TurnCompleted { .. }] if text == "start and end")
                );
            }
        }
    }

    #[test]
    fn cancellation_before_the_first_delta_preserves_the_gap() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_post(100, Some("original".into()));
        parser.posted();
        parser.admission.begin("steer".into(), "tag".into());
        let probe = parser.reconnected().unwrap();
        parser.push_value(&ev("session.inbox.cancelled", json!({"inboxID":"steer"})));
        let mut events = parser.push_value(&json!({
            "type":"session.text.delta","data":{"assistantMessageID":"a","delta":"tail"}
        }));
        events.extend(parser.settle_from_history(&probe, &saved_blocks("a", &["first tail"])));
        assert!(events.iter().any(|event| matches!(event,
            HarnessEvent::TextDelta { text } if text == "first tail"
        )));
    }

    #[test]
    fn a_cancelled_or_withdrawn_steer_keeps_the_tail_until_the_block_is_complete() {
        for cancelled in [true, false] {
            for source in ["live", "saved", "missing"] {
                let mut parser = OpenCodeParser::new();
                parser.adopt_session(OWN);
                parser.begin_post(100, Some("original".into()));
                parser.posted();
                parser.admission.begin("steer".into(), "tag".into());
                let probe = parser.reconnected().unwrap();
                parser.push_value(&json!({
                    "type":"session.text.delta","data":{"assistantMessageID":"a","delta":"tail"}
                }));
                let released = if cancelled {
                    parser.push_value(&ev("session.inbox.cancelled", json!({"inboxID":"steer"})))
                } else {
                    parser.withdraw_steer("steer")
                };
                assert!(
                    !released
                        .iter()
                        .any(|e| matches!(e, HarnessEvent::TextDelta { .. }))
                );
                let mut events = Vec::new();
                if source == "live" {
                    events.extend(parser.push_value(&json!({
                        "type":"session.text.ended","data":{"assistantMessageID":"a","text":"beginning tail"}
                    })));
                }
                if source == "saved" {
                    events.extend(
                        parser.settle_from_history(&probe, &saved_blocks("a", &["beginning tail"])),
                    );
                } else {
                    events.extend(parser.push_value(&own("session.execution.succeeded")));
                }
                let expected = if source == "missing" {
                    "tail"
                } else {
                    "beginning tail"
                };
                assert!(matches!(events.as_slice(), [
                    HarnessEvent::TextDelta { text }, HarnessEvent::TurnCompleted { .. }
                ] if text == expected));
            }
        }
    }

    #[test]
    fn a_reconnect_in_the_middle_of_a_block_keeps_its_end_once() {
        for source in ["live", "saved", "missing"] {
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_send(100);
            let delta = |text: &str| json!({"type":"session.text.delta","data":{"assistantMessageID":"a","delta":text}});
            let mut events = parser.push_value(&delta("one"));
            let probe = parser.reconnected().unwrap();
            events.extend(parser.push_value(&delta("three")));
            if source == "live" {
                events.extend(parser.push_value(&json!({"type":"session.text.ended","data":{"assistantMessageID":"a","text":"one二three"}})));
            }
            if source == "saved" {
                let end = saved_blocks("a", &["one二three"]);
                events.extend(parser.settle_from_history(&probe, &end));
            } else {
                events.extend(parser.push_value(&own("session.execution.succeeded")));
            }
            let reply: String = events
                .iter()
                .filter_map(|event| match event {
                    HarnessEvent::TextDelta { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(
                reply,
                if source == "missing" {
                    "onethree"
                } else {
                    "one二three"
                }
            );
            assert_eq!(ended(&events), [TurnStatus::Completed]);
        }
    }

    #[test]
    fn two_gaps_in_a_block_keep_the_live_pieces_in_order() {
        for live in [true, false] {
            for (full, expected) in [
                ("onetwothreefourfive", "onetwothreefourfive"),
                ("onetwoOLDfourfive", "onethreefive"),
                ("onefivethree", "onethreefive"),
            ] {
                let mut parser = OpenCodeParser::new();
                parser.adopt_session(OWN);
                parser.begin_send(100);
                let delta = |text: &str| json!({"type":"session.text.delta","data":{"assistantMessageID":"a","delta":text}});
                let mut events = parser.push_value(&delta("one"));
                parser.reconnected().unwrap();
                events.extend(parser.push_value(&delta("three")));
                let probe = parser.reconnected().unwrap();
                events.extend(parser.push_value(&delta("five")));
                if live {
                    events.extend(parser.push_value(&json!({
                        "type":"session.text.ended","data":{"assistantMessageID":"a","text":full}
                    })));
                    events.extend(parser.push_value(&own("session.execution.succeeded")));
                } else {
                    events.extend(parser.settle_from_history(&probe, &saved_blocks("a", &[full])));
                }
                let reply: String = events
                    .iter()
                    .filter_map(|event| match event {
                        HarnessEvent::TextDelta { text } => Some(text.as_str()),
                        _ => None,
                    })
                    .collect();
                assert_eq!(reply, expected);
                assert_eq!(ended(&events), [TurnStatus::Completed]);
            }
        }
    }

    #[test]
    fn a_stale_copy_cannot_replace_resumed_words_even_at_the_same_length() {
        for stale in ["oneOLD", "one longer OLD"] {
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_send(100);
            let delta = |text: &str| json!({"type":"session.text.delta","data":{"assistantMessageID":"a","delta":text}});
            parser.push_value(&delta("one"));
            let probe = parser.reconnected().unwrap();
            parser.push_value(&delta("NEW"));
            assert!(
                parser
                    .push_value(&json!({
                        "type":"session.text.ended","data":{"assistantMessageID":"a","text":stale}
                    }))
                    .is_empty()
            );
            let events = parser.settle_from_history(&probe, &saved_blocks("a", &[stale]));
            assert!(
                matches!(events.as_slice(), [HarnessEvent::TextDelta { text }, HarnessEvent::TurnCompleted { .. }] if text == "NEW")
            );
        }
    }

    #[test]
    fn live_and_saved_endings_must_extend_the_same_block() {
        for (id, full, expected) in [("a", "écho", "cho"), ("a", "echo", ""), ("b", "écho", "")] {
            let mut parser = OpenCodeParser::new();
            parser.adopt_session(OWN);
            parser.begin_send(100);
            parser.push_value(
                &json!({"type":"session.text.delta","data":{"assistantMessageID":"a","delta":"é"}}),
            );
            let mut events = parser.push_value(&json!({
                "type":"session.text.ended",
                "data":{"assistantMessageID":"a","text":if id == "a" { full } else { "" }}
            }));
            let end = saved_blocks(id, &[full]);
            events.extend(parser.settle_from_history(&parser.turn_probe().unwrap(), &end));
            let tail: String = events
                .iter()
                .filter_map(|event| match event {
                    HarnessEvent::TextDelta { text } => Some(text.as_str()),
                    _ => None,
                })
                .collect();
            assert_eq!(tail, expected);
        }
    }

    #[test]
    fn restored_messages_have_a_blank_line_between_them_but_blocks_do_not() {
        let mut parser = OpenCodeParser::new();
        parser.adopt_session(OWN);
        parser.begin_send(100);
        let messages = [
            idle("succeeded", 300),
            json!({"type":"assistant", "time":{"created":250}, "content":[
                {"type":"text","text":""}, {"type":"text","text":"Next."}
            ]}),
            json!({"type":"assistant", "time":{"created":200}, "content":[
                {"type":"text","text":"First"}, {"type":"text","text":"."}
            ]}),
        ];
        let end = history_end(&messages, Some(100)).unwrap();
        let events = parser.settle_from_history(&parser.turn_probe().unwrap(), &end);
        let text: String = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::TextDelta { text } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(text, "First.\n\nNext.");
    }

    #[test]
    fn history_end_reads_the_newest_idle_and_this_turns_reply() {
        let messages = vec![
            idle("interrupted", 300),
            json!({ "type": "assistant", "time": { "created": 250 }, "content": [
                { "type": "reasoning", "text": "hmm" }, { "type": "text", "text": "second" } ] }),
            json!({ "type": "assistant", "time": { "created": 200 }, "content": [
                { "type": "text", "text": "first" } ] }),
            json!({ "type": "assistant", "time": { "created": 50 }, "content": [
                { "type": "text", "text": "an earlier turn" } ] }),
            idle("succeeded", 40),
        ];
        let end = history_end(&messages, Some(100)).expect("an end");
        assert_eq!(end.outcome, "interrupted");
        assert!(matches!(end.parts.as_slice(),
            [HistoryPart::Text { text: first, .. }, HistoryPart::Text { text: second, .. }]
                if first == "first" && second == "second"));
        assert_eq!(history_end(&messages, Some(400)), None);
        assert_eq!(history_end(&messages[2..4], None), None);
    }
}
