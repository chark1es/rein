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
//! without starting anything. A steer waits for the replacement turn and
//! reaches it. A retry Codex refuses ends the turn with the original failure.

use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::time::Duration;

use serde_json::{Value, json};
use tokio::sync::{Notify, mpsc, oneshot};

use super::transport::Transport;
use super::{REQUEST_TIMEOUT, SharedState, encode_frame, id_key, lock, send_interrupt};
use crate::{HarnessEvent, TransportCloseKind};
use rein_protocol::AgentState;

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

/// What the retry task shares with the session's reader.
#[derive(Clone)]
pub(super) struct Links {
    pub transport: Transport,
    pub stdin_tx: mpsc::Sender<Vec<u8>>,
    pub shared: Arc<std::sync::Mutex<SharedState>>,
    pub interrupt_requested: Arc<AtomicBool>,
    pub next_id: Arc<AtomicU64>,
    /// Frames the reader handles as if Codex had sent them, for a retry that
    /// ends without a replacement turn.
    pub frames: mpsc::Sender<Value>,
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
    /// The person's `turn/start` with its input emptied.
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
pub(super) fn retry_params(mut params: Value) -> Value {
    params["input"] = json!([]);
    params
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
        // A closed transport is the supervisor's to report.
        if links.transport.health.is_closed() {
            return;
        }
        if links.interrupt_requested.load(Ordering::SeqCst) {
            let _ = links.frames.send(ended(&retry, "interrupted")).await;
            return;
        }
        match start(&links, &retry.params).await {
            Ok(Some(turn_id)) => adopt(&links, &retry, turn_id).await,
            Ok(None) => {}
            Err(message) => {
                tracing::warn!(
                    target: "rein_harness::codex",
                    %message,
                    "Codex refused the capacity retry"
                );
                let _ = links.frames.send(ended(&retry, "failed")).await;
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
        state.settled.notify_waiters();
        owed
    };
    if owed {
        let _ = send_interrupt(&links.stdin_tx, &retry.thread_id, &turn_id).await;
    }
}

/// Sends `turn/start`. `Ok(None)` means the transport closed, which the
/// supervisor reports; `Err` is Codex's refusal.
async fn start(links: &Links, params: &Value) -> Result<Option<String>, String> {
    let id = Value::from(links.next_id.fetch_add(1, Ordering::SeqCst));
    let key = id_key(&id);
    let (sender, receiver) = oneshot::channel();
    if !links.transport.register(key.clone(), sender) {
        return Ok(None);
    }
    let frame = json!({ "id": id, "method": "turn/start", "params": params });
    let reply = tokio::time::timeout(REQUEST_TIMEOUT, async {
        let bytes = encode_frame(frame).map_err(|error| error.to_string())?;
        if links.stdin_tx.send(bytes).await.is_err() {
            return Ok(None);
        }
        match receiver.await {
            Ok(Ok(result)) => Ok(Some(result)),
            Ok(Err((_, message))) => Err(message),
            Err(_) => Ok(None),
        }
    })
    .await;
    lock(&links.transport.pending).remove(&key);
    match reply {
        Ok(Ok(Some(result))) => Ok(result["turn"]["id"].as_str().map(str::to_owned)),
        Ok(Ok(None)) => Ok(None),
        Ok(Err(message)) => Err(message),
        Err(_) => {
            // As for the person's own turn/start: an app-server that does not
            // answer within the budget is wedged.
            links.transport.close(
                TransportCloseKind::Read,
                format!(
                    "codex turn/start timed out after {} s",
                    REQUEST_TIMEOUT.as_secs()
                ),
            );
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
        let retried = retry_params(params);
        assert_eq!(retried["input"], json!([]));
        assert_eq!(retried["threadId"], "thread-1");
        assert_eq!(retried["model"], "gpt-6.1");
        assert_eq!(retried["effort"], "high");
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
