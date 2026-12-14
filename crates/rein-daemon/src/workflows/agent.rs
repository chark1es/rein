//! Agent steps: a real thread, started through the thread manager, whose
//! finished turn becomes the step's output.
//!
//! The thread id is chosen and checkpointed before the thread is created, so
//! a daemon that stops in between finds the step after a restart and either
//! creates that exact thread or waits for the one that already exists. Turns
//! the stop cut short continue on their own (ADR-117), so a resumed step waits
//! for the thread to settle rather than starting a second one.

use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rein_protocol::{Event, HostId, Item, MessageRole, ThreadId, TurnStatus};
use tokio::sync::{broadcast, watch};

use crate::threads::{NewThread, ThreadManager};

use super::definition::AgentStep;

/// How an agent step ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentEnd {
    /// The turn finished; its reply.
    Replied(String),
    /// The turn ended without finishing.
    Failed(String),
    /// The time limit passed; the turn still has to be stopped.
    TimedOut,
    /// The run was cancelled; the turn still has to be stopped.
    Cancelled,
    /// The daemon is stopping. The turn is left alone and nothing is
    /// recorded; the restarted daemon resumes the wait.
    Detached,
}

/// Where agent steps run. The daemon uses the thread manager; tests use a
/// fake.
#[async_trait]
pub trait AgentHost: Send + Sync {
    /// Whether the thread exists.
    async fn exists(&self, thread_id: &ThreadId) -> bool;
    /// Creates the thread with the step's first prompt.
    async fn start(
        &self,
        thread_id: &ThreadId,
        step: &AgentStep,
        prompt: String,
    ) -> Result<(), String>;
    /// Asks the thread's turn to stop, if one is running. An error means the
    /// stop did not reach the harness and the turn may still be running.
    async fn stop(&self, thread_id: &ThreadId) -> Result<(), String>;
    /// Waits at most `patience` for the thread to have no turn running.
    /// `Some(true)` once it has none, `Some(false)` when it still runs, and
    /// `None` when the run's driver went away (the daemon is stopping).
    async fn settle(
        &self,
        thread_id: &ThreadId,
        cancel: &mut watch::Receiver<bool>,
        patience: Duration,
    ) -> Option<bool>;
    /// Waits until the thread's turn settles, the run is cancelled or the
    /// time limit passes. On cancel and timeout the turn is left running:
    /// the caller stops it and keeps the run's slot until it has settled.
    async fn wait(
        &self,
        thread_id: &ThreadId,
        cancel: watch::Receiver<bool>,
        timeout: Duration,
    ) -> AgentEnd;
}

/// How long a thread must stay settled on an interrupted turn before the step
/// counts it as interrupted: a restart's continuation starts a new turn
/// within this.
const INTERRUPT_GRACE: Duration = Duration::from_secs(15);

/// How often a waiting step re-reads the thread even without an event.
const RECHECK: Duration = Duration::from_secs(2);

/// [`AgentHost`] over the daemon's thread manager.
pub struct ManagerAgentHost {
    manager: Arc<ThreadManager>,
    host: HostId,
}

impl ManagerAgentHost {
    /// Wraps the manager; threads start on `host`.
    pub fn new(manager: Arc<ThreadManager>, host: HostId) -> Self {
        Self { manager, host }
    }

    /// The thread's last turn outcome, when it has settled.
    async fn settled(&self, thread_id: &ThreadId) -> Result<Option<(TurnStatus, String)>, String> {
        if self.manager.thread_is_busy(thread_id).await {
            return Ok(None);
        }
        let snapshot = self
            .manager
            .get_thread(thread_id, 0)
            .await
            .map_err(|error| format!("The agent's thread could not be read: {error}"))?;
        Ok(last_turn(
            snapshot.events.into_iter().map(|event| event.event),
        ))
    }
}

/// The last settled turn's status and its final answer: the last assistant
/// message that belongs to that turn.
///
/// A progress note before a tool call is not the answer, and a turn that
/// ended without a message has an empty answer rather than an earlier turn's.
fn last_turn(events: impl IntoIterator<Item = Event>) -> Option<(TurnStatus, String)> {
    let events: Vec<Event> = events.into_iter().collect();
    let (turn, status) = events.iter().rev().find_map(|event| match event {
        Event::TurnCompleted {
            turn_id, status, ..
        } => Some((turn_id.clone(), *status)),
        _ => None,
    })?;
    let reply = events
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::ItemCompleted {
                turn_id,
                item:
                    Item::Message {
                        role: MessageRole::Assistant,
                        text,
                        ..
                    },
                ..
            } if *turn_id == turn && !text.trim().is_empty() => Some(text.trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default();
    Some((status, reply))
}

fn describe(status: TurnStatus) -> &'static str {
    match status {
        TurnStatus::Completed => "finished",
        TurnStatus::Failed => "The agent's turn failed. Open its thread for the error.",
        TurnStatus::Interrupted => "The agent's turn was interrupted.",
        TurnStatus::TokenLimit | TurnStatus::TurnLimit => {
            "The agent's turn stopped at a usage limit."
        }
    }
}

#[async_trait]
impl AgentHost for ManagerAgentHost {
    async fn exists(&self, thread_id: &ThreadId) -> bool {
        self.manager.thread_meta(thread_id).await.is_some()
    }

    async fn stop(&self, thread_id: &ThreadId) -> Result<(), String> {
        self.manager
            .interrupt(thread_id)
            .await
            .map_err(|error| error.to_string())
    }

    async fn settle(
        &self,
        thread_id: &ThreadId,
        cancel: &mut watch::Receiver<bool>,
        patience: Duration,
    ) -> Option<bool> {
        let mut events = self.manager.subscribe();
        let deadline = tokio::time::Instant::now() + patience;
        loop {
            if !self.manager.thread_is_busy(thread_id).await {
                return Some(true);
            }
            if tokio::time::Instant::now() >= deadline {
                return Some(false);
            }
            let recheck = tokio::time::sleep(RECHECK);
            tokio::pin!(recheck);
            loop {
                tokio::select! {
                    event = events.recv() => match event {
                        Ok(wire) => {
                            if matches!(
                                &wire.event,
                                Event::TurnCompleted { thread_id: ended, .. } if ended == thread_id
                            ) {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => break,
                        Err(broadcast::error::RecvError::Closed) => return None,
                    },
                    _ = &mut recheck => break,
                    changed = cancel.changed() => {
                        if changed.is_err() {
                            return None;
                        }
                    }
                    _ = tokio::time::sleep_until(deadline) => break,
                }
            }
        }
    }

    async fn start(
        &self,
        thread_id: &ThreadId,
        step: &AgentStep,
        prompt: String,
    ) -> Result<(), String> {
        self.manager
            .create_thread(NewThread {
                thread_id: Some(thread_id.clone()),
                parent_thread_id: None,
                subagent_id: None,
                host: self.host.clone(),
                harness: step.harness,
                agent_id: step.agent_id.clone(),
                workspace_path: super::expand_home(&step.project),
                model: step.model.clone(),
                prompt,
                attachments: Vec::new(),
                runtime_mode: step.mode,
                reasoning_effort: None,
                fast: false,
                worktree: None,
                start_from_origin: false,
                chat: false,
                start_id: None,
            })
            .await
            .map(|_| ())
            .map_err(|error| format!("The agent could not start: {error}"))
    }

    async fn wait(
        &self,
        thread_id: &ThreadId,
        mut cancel: watch::Receiver<bool>,
        timeout: Duration,
    ) -> AgentEnd {
        let mut events = self.manager.subscribe();
        let deadline = tokio::time::Instant::now() + timeout;
        let mut interrupted_since: Option<Instant> = None;
        loop {
            if *cancel.borrow() {
                return AgentEnd::Cancelled;
            }
            match self.settled(thread_id).await {
                Err(error) => return AgentEnd::Failed(error),
                Ok(Some((TurnStatus::Completed, reply))) => return AgentEnd::Replied(reply),
                Ok(Some((TurnStatus::Interrupted, _))) => {
                    let since = *interrupted_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= INTERRUPT_GRACE {
                        return AgentEnd::Failed(describe(TurnStatus::Interrupted).into());
                    }
                }
                Ok(Some((status, _))) => return AgentEnd::Failed(describe(status).into()),
                Ok(None) => interrupted_since = None,
            }
            let recheck = tokio::time::sleep(RECHECK);
            tokio::pin!(recheck);
            // Wake for this thread's turn ending, the periodic re-read, a
            // cancel or the deadline; other threads' events are skipped
            // without reading anything.
            loop {
                tokio::select! {
                    event = events.recv() => match event {
                        Ok(wire) => {
                            if matches!(
                                &wire.event,
                                Event::TurnCompleted { thread_id: ended, .. } if ended == thread_id
                            ) {
                                break;
                            }
                        }
                        Err(broadcast::error::RecvError::Lagged(_)) => break,
                        Err(broadcast::error::RecvError::Closed) => return AgentEnd::Detached,
                    },
                    _ = &mut recheck => break,
                    changed = cancel.changed() => {
                        if changed.is_err() {
                            // The run's driver went away: the daemon is
                            // stopping. Leave the turn alone; a restart
                            // resumes the wait.
                            return AgentEnd::Detached;
                        }
                        break;
                    }
                    _ = tokio::time::sleep_until(deadline) => return AgentEnd::TimedOut,
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::{TurnId, Usage};

    fn said(turn: &str, text: &str) -> Event {
        Event::ItemCompleted {
            thread_id: ThreadId::new("th_step"),
            turn_id: TurnId::new(turn),
            item: Item::Message {
                item_id: format!("{turn}:{text}"),
                role: MessageRole::Assistant,
                text: text.into(),
                attachments: Vec::new(),
            },
            at: None,
        }
    }

    fn ended(turn: &str, status: TurnStatus) -> Event {
        Event::TurnCompleted {
            thread_id: ThreadId::new("th_step"),
            turn_id: TurnId::new(turn),
            usage: Usage::default(),
            status,
            changes: None,
        }
    }

    #[test]
    fn the_answer_is_the_last_message_of_the_finished_turn() {
        // A progress note before a tool call is not the answer.
        let events = vec![
            said("t1", "Let me run the tests first."),
            said("t1", "  "),
            said("t1", "ok"),
            ended("t1", TurnStatus::Completed),
        ];
        assert_eq!(
            last_turn(events),
            Some((TurnStatus::Completed, "ok".to_owned()))
        );
    }

    #[test]
    fn a_silent_continuation_does_not_inherit_an_earlier_reply() {
        let events = vec![
            said("t1", "first answer"),
            ended("t1", TurnStatus::Interrupted),
            // The restart's continuation finished without saying anything.
            ended("t2", TurnStatus::Completed),
        ];
        assert_eq!(
            last_turn(events),
            Some((TurnStatus::Completed, String::new()))
        );
        assert_eq!(last_turn(vec![said("t1", "still going")]), None);
    }
}
