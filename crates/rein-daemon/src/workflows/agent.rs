//! Agent steps: a real thread, started through the thread manager, whose
//! finished turn becomes the step's output.
//!
//! The thread id is chosen and checkpointed before the thread is created, so
//! a daemon that stops in between finds the step after a restart and either
//! creates that exact thread or waits for the one that already exists. Turns
//! the stop cut short continue on their own (ADR-117), so a resumed step waits
//! for the thread to settle rather than starting a second one.

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use rein_protocol::{Event, HostId, Item, MessageRole, ThreadId, TurnId, TurnStatus};
use tokio::sync::{broadcast, watch};

use crate::threads::{
    NewThread, ThreadManager, ThreadTurnState, restart_continue_item_id, resume_item_id,
};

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
    /// Makes sure nothing continues the step's turn after a restart
    /// (ADR-117): the run was cancelled, so its turn is over even if the
    /// restart cut its stop short.
    async fn forget_restart(&self, _thread_id: &ThreadId) -> Result<(), String> {
        Ok(())
    }
    /// Keeps any auto-resume on the thread from being delivered while a
    /// cancelled run's stop names it (ADR-152), until [`Self::release_resumes`].
    fn hold_resumes(&self, _thread_id: &ThreadId) {}
    /// Lets the thread's auto-resumes be delivered again once the stop has
    /// settled.
    fn release_resumes(&self, _thread_id: &ThreadId) {}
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
///
/// A step owns the turn it started, never the thread: the thread's first turn,
/// followed through rein's own continuations of it (see [`lineage`]). A
/// follow-up the person queued, or anything else the thread runs after that
/// turn, is never waited on, stopped or counted against the run's slot.
pub struct ManagerAgentHost {
    manager: Arc<ThreadManager>,
    host: HostId,
}

/// The step's own work on its thread.
#[derive(Clone, Debug, PartialEq, Eq)]
struct Lineage {
    /// The latest turn of that work.
    tail: TurnId,
    /// Whether `tail` is also the latest turn the thread started, so a pause
    /// armed now was armed by it.
    latest: bool,
    /// How `tail` ended, once it has, and its reply (or, when it failed, the
    /// error it failed with; empty when none was reported).
    ended: Option<(TurnStatus, String)>,
}

/// Where the step's turn stands right now.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Progress {
    /// It runs, waits for its session, or is paused with an auto-resume
    /// armed to continue it.
    Working,
    /// It ended, with its status and its reply or error ([`Lineage::ended`]).
    Ended(TurnStatus, String),
}

/// What the last [`ManagerAgentHost::progress`] read, so a recheck that finds
/// nothing changed skips re-reading the thread's whole log.
#[derive(Default)]
struct Seen {
    lineage: Option<Lineage>,
    state: Option<ThreadTurnState>,
}

/// The step's own work: the thread's first turn and rein's continuations of
/// it, read from the thread's durable log so a restarted daemon finds the
/// same turn.
///
/// A later turn continues the work only when rein started it for that work:
/// the continuation of a turn a restart cut short (ADR-117, opened by
/// [`restart_continue_item_id`]), or the auto-resume of a turn paused at a
/// usage limit (opened by [`resume_item_id`], and started right after it: a
/// pause is cancelled by any turn that starts in between). A message the
/// person sends or queued is none of these.
fn lineage(events: &[Event]) -> Option<Lineage> {
    let mut started: Vec<&TurnId> = Vec::new();
    let mut seen: HashSet<&TurnId> = HashSet::new();
    let mut openers: HashMap<&TurnId, &str> = HashMap::new();
    for event in events {
        match event {
            Event::TurnStarted { turn_id, .. } => {
                if seen.insert(turn_id) {
                    started.push(turn_id);
                }
            }
            Event::ItemCompleted {
                turn_id,
                item:
                    Item::Message {
                        role: MessageRole::User,
                        item_id,
                        ..
                    },
                ..
            } => {
                openers.entry(turn_id).or_insert(item_id.as_str());
            }
            _ => {}
        }
    }
    let mut tail = 0;
    for (index, turn) in started.iter().enumerate().skip(1) {
        let Some(opener) = openers.get(turn) else {
            continue;
        };
        let restarted = *opener == restart_continue_item_id(started[tail]);
        let resumed = index == tail + 1 && *opener == resume_item_id(turn);
        if restarted || resumed {
            tail = index;
        }
    }
    let turn = (*started.get(tail)?).clone();
    let ended = events.iter().find_map(|event| match event {
        Event::TurnCompleted {
            turn_id, status, ..
        } if *turn_id == turn => Some((
            *status,
            match status {
                TurnStatus::Failed => error_of(events, &turn),
                _ => reply_of(events, &turn),
            },
        )),
        _ => None,
    });
    Some(Lineage {
        latest: tail + 1 == started.len(),
        tail: turn,
        ended,
    })
}

impl ManagerAgentHost {
    /// Wraps the manager; threads start on `host`.
    pub fn new(manager: Arc<ThreadManager>, host: HostId) -> Self {
        Self { manager, host }
    }

    async fn lineage(&self, thread_id: &ThreadId) -> Result<Option<Lineage>, String> {
        let snapshot = self
            .manager
            .get_thread(thread_id, 0)
            .await
            .map_err(|error| format!("The agent's thread could not be read: {error}"))?;
        let events: Vec<Event> = snapshot
            .events
            .into_iter()
            .map(|event| event.event)
            .collect();
        Ok(lineage(&events))
    }

    /// Where the step's turn stands. `Ok(None)` when the thread is gone.
    ///
    /// The log is read on both sides of the live state, so the answer
    /// "ended" holds for one turn: a continuation that started in between
    /// moves the step's turn on, and the read is taken again.
    async fn progress(
        &self,
        thread_id: &ThreadId,
        seen: &mut Seen,
    ) -> Result<Option<Progress>, String> {
        loop {
            let Some(state) = self.manager.thread_turn_state(thread_id).await else {
                return Ok(None);
            };
            if let Some(known) = &seen.lineage {
                // Nothing changed since the last read: the step's turn still
                // runs, or the pause it armed still holds.
                let running = state.active.as_ref() == Some(&known.tail);
                let paused = seen.state.as_ref() == Some(&state)
                    && state.active.is_none()
                    && state.resume_armed
                    && known.latest;
                if running || paused {
                    seen.state = Some(state);
                    return Ok(Some(Progress::Working));
                }
            }
            let Some(before) = self.lineage(thread_id).await? else {
                // The first turn is journaled with the thread; a thread
                // without one is still being created.
                return Ok(Some(Progress::Working));
            };
            let Some(state) = self.manager.thread_turn_state(thread_id).await else {
                return Ok(None);
            };
            let working = state.active.as_ref() == Some(&before.tail)
                || (state.active.is_none() && state.resume_armed && before.latest);
            let Some(after) = self.lineage(thread_id).await? else {
                return Ok(Some(Progress::Working));
            };
            seen.state = Some(state);
            if after.tail != before.tail {
                seen.lineage = None;
                continue;
            }
            let ended = after.ended.clone();
            seen.lineage = Some(after);
            return Ok(Some(match ended {
                Some((status, reply)) if !working => Progress::Ended(status, reply),
                _ => Progress::Working,
            }));
        }
    }
}

/// The final answer of `turn`: its last assistant message.
///
/// A progress note before a tool call is not the answer, and a turn that
/// ended without a message has an empty answer rather than an earlier turn's.
fn reply_of(events: &[Event], turn: &TurnId) -> String {
    events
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
            } if turn_id == turn && !text.trim().is_empty() => Some(text.trim().to_owned()),
            _ => None,
        })
        .unwrap_or_default()
}

/// The error `turn` failed with: the last one its thread reported while it
/// ran.
///
/// The event names the thread, not the turn, so its place in the log decides:
/// after the turn's start and before its end. A notice that the turn waits for
/// its CLI's update is not a failure (ADR-227). The text is as the thread
/// shows it, with secret values already masked.
fn error_of(events: &[Event], turn: &TurnId) -> String {
    let started = events
        .iter()
        .position(|event| matches!(event, Event::TurnStarted { turn_id, .. } if turn_id == turn));
    let ended = events
        .iter()
        .position(|event| matches!(event, Event::TurnCompleted { turn_id, .. } if turn_id == turn));
    let (Some(started), Some(ended)) = (started, ended) else {
        return String::new();
    };
    events
        .get(started..ended)
        .unwrap_or_default()
        .iter()
        .rev()
        .find_map(|event| match event {
            Event::Error { message, .. }
                if !message.trim().is_empty()
                    && !crate::harness_versions::is_update_wait_notice(message) =>
            {
                Some(message.trim())
            }
            _ => None,
        })
        .map(
            |message| match message.char_indices().nth(MAX_ERROR_CHARS) {
                Some((cut, _)) => format!("{}…", &message[..cut]),
                None => message.to_owned(),
            },
        )
        .unwrap_or_default()
}

/// The longest part of a turn's error a step's own error repeats.
const MAX_ERROR_CHARS: usize = 500;

/// Why a step's turn did not finish; `error` is what a failed one reported.
fn describe(status: TurnStatus, error: &str) -> String {
    match status {
        TurnStatus::Completed => "finished".into(),
        TurnStatus::Failed if !error.is_empty() => format!("The agent's turn failed: {error}"),
        TurnStatus::Failed => "The agent's turn failed. Open its thread for the error.".into(),
        TurnStatus::Interrupted => "The agent's turn was interrupted.".into(),
        TurnStatus::TokenLimit | TurnStatus::TurnLimit => {
            "The agent's turn stopped at a usage limit.".into()
        }
    }
}

#[async_trait]
impl AgentHost for ManagerAgentHost {
    async fn exists(&self, thread_id: &ThreadId) -> bool {
        self.manager.thread_meta(thread_id).await.is_some()
    }

    /// Stops the step's own turn, never a later one, and cancels the
    /// auto-resume that turn's usage limit armed, so nothing continues the
    /// work once the run lets go of its slot.
    async fn stop(&self, thread_id: &ThreadId) -> Result<(), String> {
        let Some(lineage) = self.lineage(thread_id).await? else {
            return Ok(());
        };
        let stopped = self
            .manager
            .interrupt_turn(thread_id, &lineage.tail)
            .await
            .map_err(|error| error.to_string())?;
        // A turn parked for the pause is stopped first, so cancelling the
        // pause cannot release it; then the pause itself goes.
        let paused = || async {
            let state = self.manager.thread_turn_state(thread_id).await?;
            let lineage = self.lineage(thread_id).await.ok()??;
            (state.active.is_none() && state.resume_armed && lineage.latest).then_some(())
        };
        if paused().await.is_some() {
            match self.manager.cancel_resume(thread_id).await {
                Ok(_) => {}
                Err(error) if !stopped => return Err(error.to_string()),
                Err(error) => {
                    tracing::warn!(%thread_id, %error, "a workflow turn's auto-resume could not be cancelled");
                }
            }
        }
        Ok(())
    }

    /// Drops the restart mark only when it names the step's own turn; a
    /// turn the person started on the thread keeps its continuation.
    async fn forget_restart(&self, thread_id: &ThreadId) -> Result<(), String> {
        let Some(lineage) = self.lineage(thread_id).await? else {
            return Ok(());
        };
        self.manager
            .drop_restart_mark(thread_id, &lineage.tail)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn hold_resumes(&self, thread_id: &ThreadId) {
        self.manager.hold_resumes(thread_id);
    }

    fn release_resumes(&self, thread_id: &ThreadId) {
        self.manager.release_resumes(thread_id);
    }

    async fn settle(
        &self,
        thread_id: &ThreadId,
        cancel: &mut watch::Receiver<bool>,
        patience: Duration,
    ) -> Option<bool> {
        let mut events = self.manager.subscribe();
        let deadline = tokio::time::Instant::now() + patience;
        let mut seen = Seen::default();
        loop {
            // A failed startup read of the auto-resume schedules can leave
            // the turn's resume unseen until the ticker's retry restores it,
            // so nothing counts as settled until that read has landed.
            let known = self.manager.resume_schedules_known();
            match self.progress(thread_id, &mut seen).await {
                Ok(None) => return Some(true),
                Ok(Some(Progress::Ended(..))) if known => return Some(true),
                Ok(Some(Progress::Ended(..) | Progress::Working)) => {
                    // A crash can leave the step's turn without its completion
                    // (it armed a pause while still running), so no event will
                    // ever end it. Once nothing runs, resumes or continues it,
                    // the stop has settled.
                    if let Some(tail) = seen.lineage.as_ref().map(|lineage| lineage.tail.clone())
                        && self.manager.turn_is_over(thread_id, &tail).await == Some(true)
                    {
                        return Some(true);
                    }
                }
                Err(error) => {
                    // An unreadable log cannot name the step's turn; fall back
                    // to the thread having nothing running or armed at all.
                    tracing::warn!(%thread_id, %error, "a workflow turn's thread could not be read");
                    if self
                        .manager
                        .thread_turn_state(thread_id)
                        .await
                        .is_none_or(|state| known && state.active.is_none() && !state.resume_armed)
                    {
                        return Some(true);
                    }
                }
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
        let mut seen = Seen::default();
        loop {
            if *cancel.borrow() {
                return AgentEnd::Cancelled;
            }
            match self.progress(thread_id, &mut seen).await {
                Err(error) => return AgentEnd::Failed(error),
                Ok(None) => return AgentEnd::Failed("The agent's thread was deleted.".into()),
                Ok(Some(Progress::Ended(TurnStatus::Completed, reply))) => {
                    return AgentEnd::Replied(reply);
                }
                Ok(Some(Progress::Ended(TurnStatus::Interrupted, _))) => {
                    // A restart's continuation of this turn starts within the
                    // grace and becomes the step's turn.
                    let since = *interrupted_since.get_or_insert_with(Instant::now);
                    if since.elapsed() >= INTERRUPT_GRACE {
                        return AgentEnd::Failed(describe(TurnStatus::Interrupted, ""));
                    }
                }
                Ok(Some(Progress::Ended(status, error))) => {
                    return AgentEnd::Failed(describe(status, &error));
                }
                Ok(Some(Progress::Working)) => interrupted_since = None,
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
    use rein_protocol::Usage;

    fn turn(id: &str) -> TurnId {
        TurnId::new(id)
    }

    fn said(turn_id: &str, text: &str) -> Event {
        Event::ItemCompleted {
            thread_id: ThreadId::new("th_step"),
            turn_id: turn(turn_id),
            item: Item::Message {
                item_id: format!("{turn_id}:{text}"),
                role: MessageRole::Assistant,
                text: text.into(),
                attachments: Vec::new(),
            },
            at: None,
        }
    }

    /// A user message opening `turn_id` under `item_id`, then its start.
    fn opened(turn_id: &str, item_id: String) -> [Event; 2] {
        [
            Event::ItemCompleted {
                thread_id: ThreadId::new("th_step"),
                turn_id: turn(turn_id),
                item: Item::Message {
                    item_id,
                    role: MessageRole::User,
                    text: "prompt".into(),
                    attachments: Vec::new(),
                },
                at: None,
            },
            Event::TurnStarted {
                thread_id: ThreadId::new("th_step"),
                turn_id: turn(turn_id),
                started_at: chrono::Utc::now(),
                harness: None,
            },
        ]
    }

    fn typed(turn_id: &str) -> [Event; 2] {
        opened(turn_id, format!("item_user_{turn_id}"))
    }

    fn ended(turn_id: &str, status: TurnStatus) -> Event {
        Event::TurnCompleted {
            thread_id: ThreadId::new("th_step"),
            turn_id: turn(turn_id),
            usage: Usage::default(),
            status,
            changes: None,
            goal_continues: false,
        }
    }

    fn log(parts: Vec<Vec<Event>>) -> Vec<Event> {
        parts.into_iter().flatten().collect()
    }

    #[test]
    fn the_answer_is_the_last_message_of_the_finished_turn() {
        // A progress note before a tool call is not the answer.
        let events = log(vec![
            typed("t1").into(),
            vec![
                said("t1", "Let me run the tests first."),
                said("t1", "  "),
                said("t1", "ok"),
                ended("t1", TurnStatus::Completed),
            ],
        ]);
        assert_eq!(
            lineage(&events),
            Some(Lineage {
                tail: turn("t1"),
                latest: true,
                ended: Some((TurnStatus::Completed, "ok".to_owned())),
            })
        );
    }

    #[test]
    fn a_silent_continuation_does_not_inherit_an_earlier_reply() {
        let events = log(vec![
            typed("t1").into(),
            vec![
                said("t1", "first answer"),
                ended("t1", TurnStatus::Interrupted),
            ],
            // The restart's continuation finished without saying anything.
            opened("t2", restart_continue_item_id(&turn("t1"))).into(),
            vec![ended("t2", TurnStatus::Completed)],
        ]);
        assert_eq!(
            lineage(&events).map(|lineage| (lineage.tail, lineage.ended)),
            Some((turn("t2"), Some((TurnStatus::Completed, String::new()))))
        );
        let running = log(vec![typed("t1").into(), vec![said("t1", "still going")]]);
        assert_eq!(lineage(&running).and_then(|lineage| lineage.ended), None);
    }

    fn error(message: &str) -> Event {
        Event::Error {
            thread_id: Some(ThreadId::new("th_step")),
            message: message.into(),
            hint: None,
            retryable: false,
        }
    }

    /// Why the step whose log is `events` failed, as its run records it.
    fn failure(events: &[Event]) -> String {
        let (status, error) = lineage(events)
            .and_then(|lineage| lineage.ended)
            .expect("the turn ended");
        describe(status, &error)
    }

    #[test]
    fn a_failed_turn_says_the_error_it_failed_with() {
        let failed = log(vec![
            typed("t1").into(),
            vec![
                error("a tool call was slow"),
                said("t1", "Let me check."),
                error(" Please run /login to sign in again. "),
                ended("t1", TurnStatus::Failed),
                // The next turn's trouble is not this one's.
                error("later"),
            ],
        ]);
        assert_eq!(
            failure(&failed),
            "The agent's turn failed: Please run /login to sign in again."
        );

        let long = log(vec![
            typed("t1").into(),
            vec![error(&"é".repeat(600)), ended("t1", TurnStatus::Failed)],
        ]);
        assert_eq!(
            failure(&long),
            format!("The agent's turn failed: {}…", "é".repeat(500))
        );
    }

    #[test]
    fn a_failed_turn_without_an_error_of_its_own_says_where_to_look() {
        let generic = "The agent's turn failed. Open its thread for the error.";
        let silent = log(vec![
            typed("t1").into(),
            vec![ended("t1", TurnStatus::Failed)],
        ]);
        assert_eq!(failure(&silent), generic);

        // The error belongs to the turn a restart cut short, not to the
        // continuation that then failed.
        let earlier = log(vec![
            typed("t1").into(),
            vec![
                error("the first turn's"),
                ended("t1", TurnStatus::Interrupted),
            ],
            opened("t2", restart_continue_item_id(&turn("t1"))).into(),
            vec![ended("t2", TurnStatus::Failed)],
        ]);
        assert_eq!(failure(&earlier), generic);
    }

    /// The person's follow-up starts the moment the step's turn ends; the
    /// step's turn is still the one it started, and it has ended.
    #[test]
    fn a_queued_follow_up_is_not_the_steps_turn() {
        let events = log(vec![
            typed("t1").into(),
            vec![said("t1", "done"), ended("t1", TurnStatus::Completed)],
            typed("t2").into(),
        ]);
        assert_eq!(
            lineage(&events),
            Some(Lineage {
                tail: turn("t1"),
                latest: false,
                ended: Some((TurnStatus::Completed, "done".to_owned())),
            })
        );
    }

    #[test]
    fn an_auto_resume_continues_the_paused_turn_but_only_right_after_it() {
        let resumed = log(vec![
            typed("t1").into(),
            vec![ended("t1", TurnStatus::Failed)],
            opened("t2", resume_item_id(&turn("t2"))).into(),
        ]);
        let lineage_now = lineage(&resumed).expect("lineage");
        assert_eq!((lineage_now.tail, lineage_now.ended), (turn("t2"), None));

        // A resume of the person's own turn (t2 paused, then resumed as t3)
        // is not the step's work.
        let theirs = log(vec![
            typed("t1").into(),
            vec![ended("t1", TurnStatus::Completed)],
            typed("t2").into(),
            vec![ended("t2", TurnStatus::Failed)],
            opened("t3", resume_item_id(&turn("t3"))).into(),
        ]);
        assert_eq!(lineage(&theirs).expect("lineage").tail, turn("t1"));
    }
}
