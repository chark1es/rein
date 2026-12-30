//! Capacity retries (ADR-212).
//!
//! Codex can end a turn `failed` with `serverOverloaded` ("Selected model is
//! at capacity") although the conversation it saved is intact. The session
//! then keeps the person's turn open: the parser reports no failure and no
//! completion, the reader shows a [`HarnessEvent::ProviderRetry`], and a task
//! sends `turn/start` again on the same thread with **empty input** after a
//! backoff, so Codex continues from its own history and the message is never
//! sent twice. The replacement is a new native turn; its id is recorded like
//! any other, so a fork names it and a rewind to the person's message still
//! names the first one.
//!
//! Stop during the backoff wakes the task, which ends the turn interrupted
//! without starting anything. A steer sent during the backoff is held here,
//! in order, and returns pending at once (ADR-183); it is written to the
//! replacement when that starts, and answered with a
//! [`HarnessEvent::SteerReceipt`]. A turn that ends without a replacement
//! declines it. A retry Codex refuses ends the turn with the original
//! failure.

use std::collections::VecDeque;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Map, Value, json};
use tokio::sync::{Notify, mpsc, oneshot};

use super::transport::Transport;
use super::{
    REQUEST_TIMEOUT, SharedState, encode_frame, id_key, lock, send_interrupt, steer_request,
};
use crate::{HarnessEvent, TransportCloseKind, UserInput};
use rein_protocol::AgentState;

/// How long a held steer's `turn/steer` may take, as for a steer the person
/// sends into a running turn.
const STEER_TIMEOUT: Duration = Duration::from_secs(8);

/// How often and how patiently a capacity failure is retried.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) struct CapacityPolicy {
    /// Retries after the first failure; t3code's limit is five.
    pub max_attempts: u32,
    /// The wait before the first retry, doubled for each one after it.
    pub base: Duration,
    /// The longest wait between retries.
    pub cap: Duration,
}

impl Default for CapacityPolicy {
    fn default() -> Self {
        Self {
            max_attempts: 5,
            base: Duration::from_secs(2),
            cap: Duration::from_secs(30),
        }
    }
}

impl CapacityPolicy {
    /// The wait before retry `attempt` (from 1): 2, 4, 8, 16 then 30 s.
    pub fn delay(&self, attempt: u32) -> Duration {
        let doublings = attempt.saturating_sub(1).min(16);
        self.base.saturating_mul(1 << doublings).min(self.cap)
    }
}

/// What the session raises for its own stdout reader, which handles it in
/// order with Codex's frames.
#[derive(Debug)]
pub(super) enum Raised {
    /// A `turn/completed` for a retry that ended without a replacement,
    /// read as if Codex had sent it.
    Frame(Value),
    /// Codex answered a held steer's `turn/steer`.
    SteerAnswered { tag: String, receipt: Option<bool> },
}

/// What the retry and steer tasks share with the session's reader.
#[derive(Clone)]
pub(super) struct Links {
    pub transport: Transport,
    pub stdin_tx: mpsc::Sender<Vec<u8>>,
    pub shared: Arc<std::sync::Mutex<SharedState>>,
    pub interrupt_requested: Arc<AtomicBool>,
    pub next_id: Arc<AtomicU64>,
    /// Read by the stdout reader in order with Codex's frames.
    pub raised: mpsc::Sender<Raised>,
}

/// A steer sent while a capacity retry waited (ADR-212), kept for the
/// replacement turn.
#[derive(Debug)]
pub(super) struct HeldSteer {
    /// The daemon's id for its receipt.
    pub tag: String,
    pub input: UserInput,
}

/// The steers held for a replacement turn, oldest first.
#[derive(Debug, Default)]
pub(super) struct HeldSteers {
    queue: VecDeque<HeldSteer>,
    /// The first one is being written; its answer is not read yet.
    sending: bool,
    /// The reader stopped: nothing held can be written any more.
    closed: bool,
}

impl HeldSteers {
    /// Whether a new steer must wait behind held ones to keep their order.
    pub fn is_empty(&self) -> bool {
        self.queue.is_empty()
    }

    pub fn is_closed(&self) -> bool {
        self.closed
    }

    pub fn push(&mut self, steer: HeldSteer) {
        self.queue.push_back(steer);
    }

    /// Whether a written steer's answer is still to be read; the turn's end
    /// waits behind it, since an accepted steer belongs to that turn.
    pub fn sending(&self) -> bool {
        self.sending
    }

    /// Declines every steer not being written: the turn they waited for
    /// ended without them.
    pub fn decline_unsent(&mut self) -> Vec<HarnessEvent> {
        let keep = usize::from(self.sending).min(self.queue.len());
        self.queue
            .drain(keep..)
            .map(|steer| declined(steer.tag))
            .collect()
    }

    /// Closing before the reply leaves the steer being written uncertain.
    /// Only the untouched tail is safe to send again.
    pub fn close(&mut self) -> Vec<HarnessEvent> {
        self.closed = true;
        let events = self.decline_unsent();
        self.queue.clear();
        self.sending = false;
        events
    }

    /// Advance on either an RPC answer or timeout. Only a refusal is a
    /// negative receipt. Servers without client ids confirm by RPC reply.
    pub fn answered(
        &mut self,
        tag: &str,
        receipt: Option<bool>,
        retry_waits: bool,
    ) -> Option<HarnessEvent> {
        if !self.sending || self.queue.front().is_none_or(|steer| steer.tag != tag) {
            return None;
        }
        self.sending = false;
        if receipt == Some(false) && retry_waits {
            return None;
        }
        let steer = self.queue.pop_front()?;
        receipt.map(|accepted| HarnessEvent::SteerReceipt {
            steer_id: steer.tag,
            accepted,
        })
    }
}

fn declined(tag: String) -> HarnessEvent {
    HarnessEvent::SteerReceipt {
        steer_id: tag,
        accepted: false,
    }
}

/// Writes the first held steer to the running replacement turn, when there
/// is one and nothing else is being written. Its answer comes back through
/// the reader as [`Raised::SteerAnswered`], which writes the next.
pub(super) fn deliver_next(links: &Links) {
    let (tag, input, thread, turn, echoed) = {
        let mut state = lock(&links.shared);
        // A Stop is ending the replacement: what is held is declined at its end.
        if state.held_steers.sending
            || state.held_steers.closed
            || state.capacity_wake.is_some()
            || links.interrupt_requested.load(Ordering::SeqCst)
        {
            return;
        }
        let (Some(thread), Some(turn)) = (state.session_id.clone(), state.turn_id.clone()) else {
            return;
        };
        let Some(front) = state.held_steers.queue.front() else {
            return;
        };
        let held = (front.tag.clone(), front.input.clone());
        state.held_steers.sending = true;
        let echoed = Arc::new(AtomicBool::new(false));
        state
            .steer_echoes
            .insert(held.0.clone(), (turn.clone(), echoed.clone()));
        (held.0, held.1, thread, turn, echoed)
    };
    let links = links.clone();
    tokio::spawn(async move {
        let (method, mut params) = steer_request(&thread, &turn, &input.text, &input.attachments);
        params["clientUserMessageId"] = Value::String(tag.clone());
        let receipt = match request(&links, method, params, STEER_TIMEOUT, false).await {
            Ok(Some(_)) => lock(&links.shared).steer_acknowledged(&tag).then_some(true),
            Ok(None) => None,
            Err(code) => {
                tracing::debug!(
                    target: "rein_harness::codex",
                    method,
                    code = ?code,
                    "Codex declined a steer held for a capacity retry"
                );
                lock(&links.shared).steer_echoes.remove(&tag);
                (!echoed.load(Ordering::Acquire)).then_some(false)
            }
        };
        let _ = links
            .raised
            .send(Raised::SteerAnswered { tag, receipt })
            .await;
    });
}

/// One scheduled retry.
pub(super) struct Retry {
    pub delay: Duration,
    /// The Codex thread the turn runs on.
    pub thread_id: String,
    /// The native turn that failed.
    pub failed_turn: Option<String>,
    /// Codex's own failure, reported if the retry cannot start.
    pub failure: Value,
    /// The person's `turn/start` settings, with empty input.
    pub params: Value,
    /// Woken by Stop, which ends the wait.
    pub wake: Arc<Notify>,
}

/// The ProviderRetry the turn shows while a retry waits.
pub(super) fn notice(
    failure: &Value,
    attempt: u32,
    policy: &CapacityPolicy,
    delay: Duration,
) -> HarnessEvent {
    let detail = crate::context::provider_error(failure, "");
    HarnessEvent::ProviderRetry {
        message: crate::progress::retry_message(
            "Codex",
            Some(if detail.trim().is_empty() {
                "the model is at capacity"
            } else {
                &detail
            }),
        ),
        attempt: Some(attempt),
        max_attempts: Some(policy.max_attempts),
        delay_ms: Some(u64::try_from(delay.as_millis()).unwrap_or(u64::MAX)),
    }
}

/// The `turn/start` a retry sends: the person's own settings, no input.
///
/// Built without copying the input, which can be large (a memory block, a
/// handoff's history); only this is kept between attempts.
pub(super) fn retry_params(params: &Value) -> Value {
    let mut settings: Map<String, Value> = params
        .as_object()
        .into_iter()
        .flatten()
        .filter(|(key, _)| key.as_str() != "input")
        .map(|(key, value)| (key.clone(), value.clone()))
        .collect();
    settings.insert("input".into(), json!([]));
    Value::Object(settings)
}

/// Waits out the backoff, then starts the replacement turn.
pub(super) fn spawn(links: Links, retry: Retry) {
    tokio::spawn(async move {
        // A Stop that came before the wait was armed set the flag already.
        if !links.interrupt_requested.load(Ordering::SeqCst) {
            tokio::select! {
                () = tokio::time::sleep(retry.delay) => {}
                () = retry.wake.notified() => {}
            }
        }
        // A closed transport is the supervisor's to report; the reader
        // declines the steers held for it as it stops.
        if links.transport.health.is_closed() {
            return;
        }
        if links.interrupt_requested.load(Ordering::SeqCst) {
            let _ = links
                .raised
                .send(Raised::Frame(ended(&retry, "interrupted")))
                .await;
            return;
        }
        // The retry repeats the failed turn's settings, a held instruction
        // set included: checked against the live secrets now, at this
        // write (council A2). A set that holds a value registered since is
        // left out, and the next turn carries the clean block instead.
        let mut params = retry.params.clone();
        let guard = lock(&links.shared).instruction_guard.clone();
        if super::instructions::withhold_held_context(&mut params, guard.as_ref()) {
            lock(&links.shared).instructions_due = true;
        }
        match request(&links, "turn/start", params, REQUEST_TIMEOUT, true).await {
            Ok(Some(result)) => {
                if let Some(turn_id) = result["turn"]["id"].as_str() {
                    adopt(&links, &retry, turn_id.to_owned()).await;
                }
            }
            Ok(None) => {}
            Err(code) => {
                // Codex's message can quote the request or the provider's
                // diagnostics: only the method and code reach the log.
                tracing::warn!(
                    target: "rein_harness::codex",
                    method = "turn/start",
                    code = ?code,
                    "Codex refused the capacity retry"
                );
                let _ = links
                    .raised
                    .send(Raised::Frame(ended(&retry, "failed")))
                    .await;
            }
        }
    });
}

/// Records the replacement turn the way `send` records a turn: it becomes
/// the one Stop and steer act on, and a Stop pressed while it started is
/// delivered to it.
///
/// The reader usually got there first, from `turn/started`. Only while this
/// retry is still the one waiting is anything changed: a reply read late must
/// never touch a later retry's state.
async fn adopt(links: &Links, retry: &Retry, turn_id: String) {
    let owed = {
        let mut state = lock(&links.shared);
        let waiting = state
            .capacity_wake
            .as_ref()
            .is_some_and(|wake| Arc::ptr_eq(wake, &retry.wake));
        if !waiting {
            return;
        }
        if !state.turns.contains(&turn_id) {
            state.turns.push(turn_id.clone());
        }
        let owed = if state.starting {
            state.starting = false;
            state.turn_id = Some(turn_id.clone());
            state.state = AgentState::Thinking;
            links.interrupt_requested.load(Ordering::SeqCst)
        } else {
            false
        };
        state.capacity_wake = None;
        owed
    };
    if owed {
        let _ = send_interrupt(&links.stdin_tx, &retry.thread_id, &turn_id).await;
    } else {
        deliver_next(links);
    }
}

/// Sends one request. `Ok(None)` means the transport closed (or the request
/// timed out), which the supervisor reports; `Err` is Codex's refusal, with
/// its JSON-RPC code. A `turn/start` that is not answered in time closes the
/// transport, as for the person's own.
async fn request(
    links: &Links,
    method: &'static str,
    params: Value,
    budget: Duration,
    wedged_on_timeout: bool,
) -> Result<Option<Value>, Option<i64>> {
    let id = Value::from(links.next_id.fetch_add(1, Ordering::SeqCst));
    let key = id_key(&id);
    let (sender, receiver) = oneshot::channel();
    if !links.transport.register(key.clone(), sender) {
        return Ok(None);
    }
    let frame = json!({ "id": id, "method": method, "params": params });
    let reply = tokio::time::timeout(budget, async {
        let Ok(bytes) = encode_frame(frame) else {
            return Ok(None);
        };
        if links.stdin_tx.send(bytes).await.is_err() {
            return Ok(None);
        }
        match receiver.await {
            Ok(Ok(result)) => Ok(Some(result)),
            Ok(Err((code, _))) => Err(code),
            Err(_) => Ok(None),
        }
    })
    .await;
    lock(&links.transport.pending).remove(&key);
    match reply {
        Ok(reply) => reply,
        Err(_) => {
            if wedged_on_timeout {
                links.transport.close(
                    TransportCloseKind::Read,
                    format!("codex {method} timed out after {} s", budget.as_secs()),
                );
            }
            Ok(None)
        }
    }
}

/// The `turn/completed` that ends a turn whose retry never started.
fn ended(retry: &Retry, status: &str) -> Value {
    let mut turn = json!({ "id": retry.failed_turn, "status": status });
    if status == "failed" {
        turn["error"] = retry.failure.clone();
    }
    json!({
        "method": "turn/completed",
        "params": { "threadId": retry.thread_id, "turn": turn },
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_backoff_doubles_from_two_seconds_up_to_thirty() {
        let policy = CapacityPolicy::default();
        let waits: Vec<u64> = (1..=policy.max_attempts)
            .map(|attempt| policy.delay(attempt).as_secs())
            .collect();
        assert_eq!(waits, vec![2, 4, 8, 16, 30]);
        assert_eq!(policy.delay(40), Duration::from_secs(30));
    }

    #[test]
    fn a_retry_keeps_the_turns_settings_and_sends_no_input() {
        let params = json!({
            "threadId": "thread-1",
            "input": [{ "type": "text", "text": "hi" }],
            "model": "gpt-6.1",
            "effort": "high",
        });
        let retried = retry_params(&params);
        assert_eq!(retried["input"], json!([]));
        assert_eq!(retried["threadId"], "thread-1");
        assert_eq!(retried["model"], "gpt-6.1");
        assert_eq!(retried["effort"], "high");
    }

    #[test]
    fn a_retry_keeps_nothing_of_the_input() {
        let params = json!({"threadId": "thread-1", "input": [{"type": "text", "text": "secret"}]});
        assert!(!retry_params(&params).to_string().contains("secret"));
    }

    fn held(tag: &str) -> HeldSteer {
        HeldSteer {
            tag: tag.into(),
            input: UserInput {
                text: tag.into(),
                attachments: Vec::new(),
            },
        }
    }

    fn receipt(tag: &str, accepted: bool) -> HarnessEvent {
        HarnessEvent::SteerReceipt {
            steer_id: tag.into(),
            accepted,
        }
    }

    /// The steer being written is answered by Codex; the ones behind it are
    /// declined when the turn ends, in order.
    #[test]
    fn a_turn_end_declines_only_the_steers_not_being_written() {
        let mut steers = HeldSteers::default();
        steers.push(held("qm_1"));
        steers.push(held("qm_2"));
        steers.push(held("qm_3"));
        steers.sending = true;
        assert_eq!(
            steers.decline_unsent(),
            vec![receipt("qm_2", false), receipt("qm_3", false)]
        );
        assert!(steers.sending());
        assert_eq!(steers.answered("qm_1", None, false), None);
        assert!(steers.is_empty());
        assert!(!steers.sending());
    }

    /// Declined because the replacement failed at capacity too: kept first
    /// for the next replacement while another retry waits.
    #[test]
    fn a_steer_declined_while_another_retry_waits_is_kept_for_it() {
        let mut steers = HeldSteers::default();
        steers.push(held("qm_1"));
        steers.sending = true;
        assert_eq!(steers.answered("qm_1", Some(false), true), None);
        assert!(!steers.sending());
        assert!(!steers.is_empty());
        steers.sending = true;
        assert_eq!(
            steers.answered("qm_1", Some(false), false),
            Some(receipt("qm_1", false))
        );
        assert!(steers.is_empty());
    }

    /// An answer for a steer that is not the one being written changes
    /// nothing. Closing declines only unsent steers.
    #[test]
    fn closing_declines_only_the_unsent_steers() {
        let mut steers = HeldSteers::default();
        steers.push(held("qm_1"));
        steers.push(held("qm_2"));
        assert_eq!(
            steers.answered("qm_1", Some(false), false),
            None,
            "not being written"
        );
        steers.sending = true;
        assert_eq!(steers.close(), vec![receipt("qm_2", false)]);
        assert!(steers.is_closed());
        assert!(!steers.sending());
    }

    #[test]
    fn the_notice_counts_attempts_and_names_the_wait() {
        let failure = json!({
            "message": "Selected model is at capacity. Please try a different model.",
            "codexErrorInfo": "serverOverloaded",
        });
        let policy = CapacityPolicy::default();
        let HarnessEvent::ProviderRetry {
            message,
            attempt,
            max_attempts,
            delay_ms,
        } = notice(&failure, 2, &policy, policy.delay(2))
        else {
            panic!("a retry notice");
        };
        assert!(message.contains("at capacity"), "{message}");
        assert_eq!(
            (attempt, max_attempts, delay_ms),
            (Some(2), Some(5), Some(4_000))
        );
    }
}
