//! Agent steps: a real thread, started through the thread manager, whose
//! finished turn becomes the step's output.
//!
//! The thread id is chosen and checkpointed before the thread is created, so
//! a daemon that stops in between finds the step after a restart and either
//! creates that exact thread or waits for the one that already exists. Turns
//! the stop cut short continue on their own (ADR-117), so a resumed step waits
//! for the thread to settle rather than starting a second one.
//!
//! A step can also continue a thread that exists, wait for the turns a pull
//! request or background work starts later, and ask for a result that fits its
//! schema. [`AgentWork`] names which turn is then the step's; work on another
//! computer goes to [`RemoteAgents`].

use std::collections::{HashMap, HashSet};
use std::sync::Arc;
use std::time::{Duration, Instant};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rein_protocol::{Event, HostId, Item, MessageRole, ThreadId, ThreadWait, TurnId, TurnStatus};
use tokio::sync::{broadcast, watch};

use crate::threads::workflow_turns::{WakeKind, WorkflowMessage};
use crate::threads::{
    NewThread, ThreadManager, ThreadTurnState, client_item_id, restart_continue_item_id,
    resume_item_id,
};

use super::definition::AgentStep;
use super::remote::RemoteAgents;
use super::work::{AgentWork, Follow};

/// How an agent step ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum AgentEnd {
    /// The turn finished; its reply.
    Replied(String),
    /// The turn ended without finishing.
    Failed(String),
    /// A peer refused a status lookup. The work may still be running,
    /// so stop it before retrying the step or freeing its slot.
    Unconfirmed(String),
    /// The time limit passed; the turn still has to be stopped.
    TimedOut,
    /// The run was cancelled; the turn still has to be stopped.
    Cancelled,
    /// The daemon is stopping. The turn is left alone and nothing is
    /// recorded; the restarted daemon resumes the wait.
    Detached,
}

/// How starting an agent step's work went.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Launch {
    /// The work was started; the step waits for it.
    Started,
    /// Nothing was started, and why.
    Refused(String),
    /// The run was cancelled before anything was sent.
    Dropped,
    /// Looking for an answer about the start was cut short. The work may run,
    /// so the step ends as a wait that ended this way does.
    Unsettled(AgentEnd),
}

/// Where agent steps run. The daemon uses the thread manager; tests use a
/// fake.
#[async_trait]
pub trait AgentHost: Send + Sync {
    /// Names the step's work, to be saved before anything starts. `continues`
    /// is the existing thread a step with `thread` goes on in.
    async fn place(
        &self,
        step: &AgentStep,
        continues: Option<ThreadId>,
    ) -> Result<AgentWork, String> {
        Ok(AgentWork::new(continues, step.mode, step.follow))
    }
    /// Whether the work was started: its thread exists, or its message
    /// reached the thread it continues. An error leaves the checkpoint and
    /// any pending stop in place until the work can be read again.
    async fn exists(&self, work: &AgentWork) -> Result<bool, String>;
    /// Starts the work with the step's prompt: creates the thread, or sends
    /// the prompt to the one it continues.
    async fn start(&self, work: &AgentWork, step: &AgentStep, prompt: String)
    -> Result<(), String>;
    /// [`Self::start`] for work that may be on another computer, where a start
    /// can go unanswered. `fresh` work was placed just now, so nothing of it
    /// was ever sent; other work may have been started before a restart.
    async fn launch(
        &self,
        work: &AgentWork,
        _fresh: bool,
        step: &AgentStep,
        prompt: String,
        _cancel: watch::Receiver<bool>,
        _timeout: Duration,
    ) -> Launch {
        match self.start(work, step, prompt).await {
            Ok(()) => Launch::Started,
            Err(error) => Launch::Refused(error),
        }
    }
    /// When the answer just given was finished, where that is what tells the
    /// next answer from it.
    async fn finished_at(&self, _work: &AgentWork) -> Result<Option<DateTime<Utc>>, String> {
        Ok(None)
    }
    /// Sends the correction `work` carries. Sending it again does nothing.
    async fn correct(&self, _work: &AgentWork) -> Result<(), String> {
        Ok(())
    }
    /// Asks the thread's turn to stop, if one is running. An error means the
    /// stop did not reach the harness and the turn may still be running.
    async fn stop(&self, work: &AgentWork) -> Result<(), String>;
    /// Makes sure nothing continues the step's turn after a restart
    /// (ADR-117): the run was cancelled, so its turn is over even if the
    /// restart cut its stop short.
    async fn forget_restart(&self, _work: &AgentWork) -> Result<(), String> {
        Ok(())
    }
    /// Keeps any auto-resume on the thread from being delivered while a
    /// cancelled run's stop names it (ADR-152), until [`Self::release_resumes`].
    fn hold_resumes(&self, _work: &AgentWork) {}
    /// Lets the thread's auto-resumes be delivered again once the stop has
    /// settled.
    fn release_resumes(&self, _work: &AgentWork) {}
    /// Waits at most `patience` for the thread to have no turn running.
    /// `Some(true)` once it has none, `Some(false)` when it still runs, and
    /// `None` when the run's driver went away (the daemon is stopping).
    async fn settle(
        &self,
        work: &AgentWork,
        cancel: &mut watch::Receiver<bool>,
        patience: Duration,
    ) -> Option<bool>;
    /// Waits until the work's turn settles, and what the step follows after it
    /// ([`Follow`]) has gone quiet, the run is cancelled or the time limit
    /// passes. On cancel and timeout the turn is left running:
    /// the caller stops it and keeps the run's slot until it has settled.
    async fn wait(
        &self,
        work: &AgentWork,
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

/// How long a thread with nothing left to wait for must stay idle before a
/// step that follows it is over: the turn a finished task or a merged pull
/// request starts begins within this.
const WAKE_GRACE: Duration = Duration::from_secs(15);

/// [`AgentHost`] over the daemon's thread manager.
///
/// A step owns the turn it started, never the thread: the thread's first turn
/// or the one its own message opened, followed through rein's own
/// continuations of it (see [`lineage`]) and, when the step asks for that,
/// through the turns what it waits for starts. A follow-up the person queued,
/// or anything else the thread runs after that turn, is never waited on,
/// stopped or counted against the run's slot.
pub struct ManagerAgentHost {
    manager: Arc<ThreadManager>,
    host: HostId,
    remote: RemoteAgents,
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
    /// How many of its turns something the step waited for started.
    wakes: usize,
}

/// Where the step's turn stands right now.
#[derive(Clone, Debug, PartialEq, Eq)]
enum Progress {
    /// It runs, waits for its session, or is paused with an auto-resume
    /// armed to continue it.
    Working,
    /// It ended, with its status and its reply or error ([`Lineage::ended`]).
    Ended(TurnStatus, String),
    /// Its message is not in the thread and never opened a turn: it was taken
    /// out of the queue, or never sent.
    Unsent,
}

/// What the last [`ManagerAgentHost::progress`] read, so a recheck that finds
/// nothing changed skips re-reading the thread's whole log.
#[derive(Default)]
struct Seen {
    lineage: Option<Lineage>,
    state: Option<ThreadTurnState>,
    /// A turn of the thread ended since, so the log is read again.
    stale: bool,
}

/// The step's own work: the thread's first turn, or the one the message
/// `opener` opened, and rein's continuations of it, read from the thread's
/// durable log so a restarted daemon finds the same turn. `None` while no such
/// turn exists.
///
/// A later turn continues the work only when rein started it for that work:
/// the continuation of a turn a restart cut short (ADR-117, opened by
/// [`restart_continue_item_id`]), or the auto-resume of a turn paused at a
/// usage limit (opened by [`resume_item_id`], and started right after it: a
/// pause is cancelled by any turn that starts in between). A message the
/// person sends or queued is none of these.
///
/// With `follow`, a turn that a watched pull request or finished background
/// work started later is the step's too, whatever ran in between.
fn lineage(events: &[Event], opener: Option<&str>, follow: Option<Follow>) -> Option<Lineage> {
    let mut started: Vec<TurnId> = Vec::new();
    let mut seen: HashSet<&TurnId> = HashSet::new();
    let mut openers: HashMap<TurnId, &str> = HashMap::new();
    for event in events {
        match event {
            Event::TurnStarted { turn_id, .. } => {
                if seen.insert(turn_id) {
                    started.push(turn_id.clone());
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
                openers.entry(turn_id.clone()).or_insert(item_id.as_str());
            }
            _ => {}
        }
    }
    let tail = match opener {
        None => 0,
        // Usually the message that opened its turn. One the person sent into
        // a running turn instead is answered by that turn.
        Some(opener) => {
            let turn = events.iter().find_map(|event| match event {
                Event::ItemCompleted {
                    turn_id,
                    item: Item::Message { item_id, .. },
                    ..
                } if item_id == opener => Some(turn_id),
                _ => None,
            })?;
            started.iter().position(|started| started == turn)?
        }
    };
    let (tail, wakes) = continuations(&started, &openers, tail, follow);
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
        wakes,
    })
}

fn continuations(
    started: &[TurnId],
    openers: &HashMap<TurnId, &str>,
    mut tail: usize,
    follow: Option<Follow>,
) -> (usize, usize) {
    let mut wakes = 0;
    for (index, turn) in started.iter().enumerate().skip(tail + 1) {
        let kind = match openers.get(turn) {
            // No message opened it: the harness started it by itself, for
            // background work it ran or a wake-up it kept.
            None => Some(WakeKind::Background),
            Some(opener) => WakeKind::of_item(opener),
        };
        let followed = follow.is_some_and(|follow| match kind {
            Some(WakeKind::PullRequest) => follow.pull_request,
            Some(WakeKind::Background) => follow.background,
            None => false,
        });
        if followed {
            tail = index;
            wakes += 1;
            continue;
        }
        let Some(opener) = openers.get(turn) else {
            continue;
        };
        let restarted = *opener == restart_continue_item_id(&started[tail]);
        let resumed = index == tail + 1 && *opener == resume_item_id(turn);
        if restarted || resumed {
            tail = index;
        }
    }
    (tail, wakes)
}

/// The item index answers a queued miss without reading the thread. On a
/// hit, keep only turn order, the first user item and event locations. Read
/// the chosen turn's answer from the same SQLite snapshot as those markers.
async fn stored_lineage(
    reader: &sqlx::SqlitePool,
    id: &ThreadId,
    opener: Option<&str>,
    follow: Option<Follow>,
) -> Result<Option<Lineage>, crate::journal::JournalError> {
    let mut tx = reader.begin().await?;
    let first = if let Some(opener) = opener {
        let turn: Option<String> = sqlx::query_scalar(
            "SELECT json_extract(event_json, '$.turn_id')
               FROM daemon_wire_events INDEXED BY idx_daemon_wire_events_item
              WHERE json_extract(event_json, '$.type') = 'item_completed'
                AND json_extract(event_json, '$.item.item_id') = ?
                AND thread_id = ? AND json_extract(event_json, '$.item.kind') = 'message'
              ORDER BY seq LIMIT 1",
        )
        .bind(opener)
        .bind(id.as_str())
        .fetch_optional(&mut *tx)
        .await?;
        let Some(turn) = turn else { return Ok(None) };
        Some(TurnId::new(turn))
    } else {
        None
    };
    type Marker = (i64, String, Option<String>, Option<String>, Option<String>);
    let markers: Vec<Marker> = sqlx::query_as(
        "SELECT seq, json_extract(event_json, '$.type'), json_extract(event_json, '$.turn_id'),
                json_extract(event_json, '$.item.role'), json_extract(event_json, '$.item.item_id')
           FROM daemon_wire_events INDEXED BY idx_daemon_wire_events_thread_seq
          WHERE thread_id = ?
            AND (json_extract(event_json, '$.type') IN ('turn_started','turn_completed','error')
              OR (json_extract(event_json, '$.type') = 'item_completed'
                  AND json_extract(event_json, '$.item.kind') = 'message'))
          ORDER BY seq",
    )
    .bind(id.as_str())
    .fetch_all(&mut *tx)
    .await?;
    let mut started = Vec::new();
    let mut seen = HashSet::new();
    let mut openers = HashMap::new();
    for (_, kind, turn, role, item) in &markers {
        let Some(turn) = turn else { continue };
        if kind == "turn_started" && seen.insert(turn) {
            started.push(TurnId::new(turn.clone()));
        } else if role.as_deref() == Some("user")
            && let Some(item) = item
        {
            openers
                .entry(TurnId::new(turn.clone()))
                .or_insert(item.as_str());
        }
    }
    let Some(index) = started
        .iter()
        .position(|turn| first.as_ref().is_none_or(|first| first == turn))
    else {
        return Ok(None);
    };
    let (tail, wakes) = continuations(&started, &openers, index, follow);
    let turn = &started[tail];
    let mut locations = Vec::new();
    let mut running = false;
    let mut ended = false;
    for (seq, kind, of, role, _) in &markers {
        if of.as_deref() == Some(turn.as_str()) {
            if kind == "turn_started" {
                running = true;
            }
            if kind == "turn_completed" {
                ended = true;
            }
            if kind != "item_completed" || role.as_deref() == Some("assistant") {
                locations.push(*seq);
            }
        } else if kind == "error" && running && !ended {
            locations.push(*seq);
        }
    }
    let mut result = Lineage {
        tail: turn.clone(),
        latest: tail + 1 == started.len(),
        wakes,
        ended: None,
    };
    if !ended {
        return Ok(Some(result));
    }
    let bodies: Vec<String> = sqlx::query_scalar(
        "SELECT event_json FROM daemon_wire_events
          WHERE thread_id = ? AND seq IN (SELECT value FROM json_each(?)) ORDER BY seq",
    )
    .bind(id.as_str())
    .bind(serde_json::to_string(&locations)?)
    .fetch_all(&mut *tx)
    .await?;
    tx.commit().await?;
    let events = bodies
        .iter()
        .map(|json| serde_json::from_str(json))
        .collect::<Result<Vec<Event>, _>>()?;
    result.ended = lineage(&events, None, None).and_then(|result| result.ended);
    Ok(Some(result))
}

impl ManagerAgentHost {
    /// Wraps the manager; threads start on `host`.
    pub fn new(manager: Arc<ThreadManager>, host: HostId) -> Self {
        Self {
            manager,
            host,
            remote: RemoteAgents::new(None),
        }
    }

    /// Lets steps with a `machine` run on the account's other computers, over
    /// the links subagents use.
    #[must_use]
    pub fn with_computers(self, subagents: Arc<crate::subagents::SubagentManager>) -> Self {
        self.with_links(subagents)
    }

    /// [`Self::with_computers`] over any links.
    pub(super) fn with_links(mut self, computers: Arc<dyn super::remote::Computers>) -> Self {
        self.remote = RemoteAgents::new(Some(computers));
        self
    }

    /// Keeps the agent of a thread the step did not create from controlling
    /// other threads while the step's work runs there.
    fn hold(&self, work: &AgentWork) {
        if work.continues {
            self.manager.hold_for_workflow(&work.thread_id, &work.nonce);
        }
    }

    fn release(&self, work: &AgentWork) {
        if work.continues {
            self.manager
                .release_from_workflow(&work.thread_id, &work.nonce);
        }
    }

    /// Whether the message that opens the work's current turn is neither
    /// waiting nor on its way.
    async fn unsent(&self, work: &AgentWork) -> Result<bool, String> {
        let Some(message_id) = work.message_id() else {
            return Ok(false);
        };
        self.manager
            .workflow_message(&work.thread_id, &message_id)
            .await
            .map(|at| matches!(at, WorkflowMessage::Unsent | WorkflowMessage::Removed))
            .map_err(|error| error.to_string())
    }

    /// How long nothing must have started before a step that follows its
    /// thread is over; `None` while the first of what it waits for is still to
    /// come.
    async fn quiet(&self, work: &AgentWork, follow: Follow, wakes: usize) -> Option<Duration> {
        let waiting = self
            .manager
            .workflow_waits(&work.thread_id)
            .await
            .iter()
            .any(|wait| match wait {
                ThreadWait::PullRequest { .. } => follow.pull_request,
                ThreadWait::Subagents { .. }
                | ThreadWait::Task { .. }
                | ThreadWait::Wakeup { .. } => follow.background,
            });
        match (waiting, wakes) {
            (false, _) => Some(follow.quiet.min(WAKE_GRACE)),
            (true, 0) => None,
            (true, _) => Some(follow.quiet),
        }
    }

    async fn lineage(&self, work: &AgentWork) -> Result<Option<Lineage>, String> {
        let thread_id = &work.thread_id;
        let journal = self
            .manager
            .turn_journal(thread_id)
            .await
            .map_err(|error| format!("The agent's thread could not be read: {error}"))?;
        let opener = work.message_id().map(|id| client_item_id(&id));
        if let Some(reader) = journal.recovery_reader() {
            match stored_lineage(reader, thread_id, opener.as_deref(), work.following()).await {
                Ok(result) => return Ok(result),
                Err(error) if error.is_damaged_row() => {}
                Err(error) => return Err(format!("The agent's thread could not be read: {error}")),
            }
        }
        let events: Vec<Event> = journal
            .read_wire_since(thread_id, 0)
            .await
            .map_err(|error| format!("The agent's thread could not be read: {error}"))?
            .into_iter()
            .map(|event| event.event)
            .collect();
        Ok(lineage(&events, opener.as_deref(), work.following()))
    }

    /// Where the step's turn stands. `Ok(None)` when the thread is gone.
    ///
    /// The log is read on both sides of the live state, so the answer
    /// "ended" holds for one turn: a continuation that started in between
    /// moves the step's turn on, and the read is taken again.
    async fn progress(
        &self,
        work: &AgentWork,
        seen: &mut Seen,
    ) -> Result<Option<Progress>, String> {
        let thread_id = &work.thread_id;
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
                // A step can wait for hours on an idle thread; its log is not
                // read again until a turn started or ended.
                if work.following().is_some()
                    && !seen.stale
                    && state.active.is_none()
                    && !state.resume_armed
                    && seen.state.as_ref() == Some(&state)
                    && let Some((status, reply)) = &known.ended
                {
                    return Ok(Some(Progress::Ended(*status, reply.clone())));
                }
            }
            seen.stale = false;
            let Some(before) = self.lineage(work).await? else {
                // The first turn is journaled with the thread; a thread
                // without one is still being created. A message can wait
                // behind another turn, or be gone. It is looked for once
                // more: it may have started since the log was read.
                if self.unsent(work).await? && self.lineage(work).await?.is_none() {
                    return Ok(Some(Progress::Unsent));
                }
                return Ok(Some(Progress::Working));
            };
            let Some(state) = self.manager.thread_turn_state(thread_id).await else {
                return Ok(None);
            };
            let working = state.active.as_ref() == Some(&before.tail)
                || (state.active.is_none() && state.resume_armed && before.latest);
            let Some(after) = self.lineage(work).await? else {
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
    async fn place(
        &self,
        step: &AgentStep,
        continues: Option<ThreadId>,
    ) -> Result<AgentWork, String> {
        if let Some(thread_id) = &continues {
            self.manager
                .check_workflow_target(thread_id)
                .await
                .map_err(|error| format!("The thread cannot be continued: {error}"))?;
        }
        let mut work = AgentWork::new(continues, step.mode, step.follow);
        if let Some(machine) = &step.machine {
            work.computer = self
                .remote
                .resolve(machine)
                .await
                .map_err(|error| format!("`machine`: {error}"))?;
            // A path, name or id there is looked up there. Here it must be a
            // folder, as it is for every other step.
            if work.computer.is_none() {
                super::definition::check_folder(&step.project)?;
            }
        }
        Ok(work)
    }

    async fn exists(&self, work: &AgentWork) -> Result<bool, String> {
        if work.computer.is_some() {
            return Ok(self.remote.exists(work).await);
        }
        if self.manager.quarantined(&work.thread_id) {
            return Err(format!("Thread {} needs repair", work.thread_id));
        }
        match work.first_message_id() {
            Some(message_id) if work.continues => self
                .manager
                .workflow_message(&work.thread_id, &message_id)
                .await
                .map(|at| at != WorkflowMessage::Unsent)
                .or_else(|error| match error {
                    crate::threads::ManagerError::NotFound(_) => Ok(false),
                    _ => Err(error.to_string()),
                }),
            _ => Ok(self.manager.thread_meta(&work.thread_id).await.is_some()),
        }
    }

    /// Stops the step's own turn, never a later one, and cancels the
    /// auto-resume that turn's usage limit armed, so nothing continues the
    /// work once the run lets go of its slot. A message that still waits is
    /// taken back, and a step that follows its thread ends what the thread
    /// waits for.
    async fn stop(&self, work: &AgentWork) -> Result<(), String> {
        if work.computer.is_some() {
            return self.remote.stop(work).await;
        }
        let thread_id = &work.thread_id;
        if let Some(message_id) = work.message_id() {
            self.manager
                .unqueue_workflow_message(thread_id, &message_id)
                .await
                .map_err(|error| error.to_string())?;
        }
        let Some(lineage) = self.lineage(work).await? else {
            return Ok(());
        };
        let stopped = self
            .manager
            .interrupt_turn(thread_id, &lineage.tail)
            .await
            .map_err(|error| error.to_string())?;
        if work.following().is_some()
            && lineage.latest
            && let Err(error) = self.manager.end_workflow_waits(thread_id).await
        {
            tracing::warn!(%thread_id, %error, "a workflow turn's waits could not be ended");
        }
        // A turn parked for the pause is stopped first, so cancelling the
        // pause cannot release it; then the pause itself goes.
        let paused = || async {
            let state = self.manager.thread_turn_state(thread_id).await?;
            let lineage = self.lineage(work).await.ok()??;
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
    async fn forget_restart(&self, work: &AgentWork) -> Result<(), String> {
        if work.computer.is_some() {
            return Ok(());
        }
        let Some(lineage) = self.lineage(work).await? else {
            return Ok(());
        };
        self.manager
            .drop_restart_mark(&work.thread_id, &lineage.tail)
            .await
            .map(|_| ())
            .map_err(|error| error.to_string())
    }

    fn hold_resumes(&self, work: &AgentWork) {
        if work.computer.is_none() {
            self.manager.hold_resumes(&work.thread_id);
        }
    }

    fn release_resumes(&self, work: &AgentWork) {
        if work.computer.is_none() {
            self.manager.release_resumes(&work.thread_id);
        }
    }

    async fn settle(
        &self,
        work: &AgentWork,
        cancel: &mut watch::Receiver<bool>,
        patience: Duration,
    ) -> Option<bool> {
        if work.computer.is_some() {
            return self.remote.settle(work, cancel, patience).await;
        }
        let settled = self.settle_here(work, cancel, patience).await;
        if settled == Some(true) {
            self.release(work);
        }
        settled
    }

    async fn start(
        &self,
        work: &AgentWork,
        step: &AgentStep,
        prompt: String,
    ) -> Result<(), String> {
        if work.computer.is_some() {
            return Err("Work on another computer is launched, not started here.".into());
        }
        let thread_id = &work.thread_id;
        if work.continues {
            return self.send(work, prompt).await;
        }
        self.manager
            .create_thread(NewThread {
                thread_id: Some(thread_id.clone()),
                parent_thread_id: None,
                subagent_id: None,
                host: self.host.clone(),
                harness: step.harness.ok_or("The step names no harness.")?,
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
                // Started by itself: the agent coordinates no other threads.
                start_id: Some(format!(
                    "{}workflow:{}",
                    crate::threads::AGENT_LAUNCH_PREFIX,
                    thread_id
                )),
            })
            .await
            .map(|_| ())
            .map_err(|error| format!("The agent could not start: {error}"))
    }

    async fn launch(
        &self,
        work: &AgentWork,
        fresh: bool,
        step: &AgentStep,
        prompt: String,
        cancel: watch::Receiver<bool>,
        timeout: Duration,
    ) -> Launch {
        if work.computer.is_some() {
            return self
                .remote
                .launch(work, fresh, step, prompt, cancel, timeout)
                .await;
        }
        match self.start(work, step, prompt).await {
            Ok(()) => Launch::Started,
            Err(error) => Launch::Refused(error),
        }
    }

    async fn finished_at(&self, work: &AgentWork) -> Result<Option<DateTime<Utc>>, String> {
        if work.computer.is_some() {
            return self.remote.finished_at(work).await.map(Some);
        }
        Ok(None)
    }

    /// On another computer the wait sends it, once it has seen that the
    /// refused answer still stands.
    async fn correct(&self, work: &AgentWork) -> Result<(), String> {
        match &work.correction {
            Some(message) if work.computer.is_none() => self.send(work, message.clone()).await,
            _ => Ok(()),
        }
    }

    async fn wait(
        &self,
        work: &AgentWork,
        cancel: watch::Receiver<bool>,
        timeout: Duration,
    ) -> AgentEnd {
        if work.computer.is_some() {
            return self.remote.wait(work, cancel, timeout).await;
        }
        self.hold(work);
        let end = self.wait_here(work, cancel, timeout).await;
        // A turn that must still be stopped, or that a restarted daemon waits
        // for, keeps the thread held.
        if matches!(end, AgentEnd::Replied(_) | AgentEnd::Failed(_)) {
            self.release(work);
        }
        end
    }
}

impl ManagerAgentHost {
    /// Sends `text` as the message that opens the work's current turn.
    async fn send(&self, work: &AgentWork, text: String) -> Result<(), String> {
        let message_id = work.message_id().ok_or("The message has no name.")?;
        self.hold(work);
        let sent = self
            .manager
            .send_workflow_message(&work.thread_id, &message_id, text, work.mode)
            .await;
        if sent.is_err() {
            self.release(work);
        }
        sent.map_err(|error| format!("The message could not be sent to the thread: {error}"))
    }

    /// [`AgentHost::settle`] for a thread on this computer.
    async fn settle_here(
        &self,
        work: &AgentWork,
        cancel: &mut watch::Receiver<bool>,
        patience: Duration,
    ) -> Option<bool> {
        let thread_id = &work.thread_id;
        let mut events = self.manager.subscribe_turn_ends();
        let deadline = tokio::time::Instant::now() + patience;
        let mut seen = Seen::default();
        loop {
            // A failed startup read of the auto-resume schedules can leave
            // the turn's resume unseen until the ticker's retry restores it,
            // so nothing counts as settled until that read has landed.
            let known = self.manager.resume_schedules_known();
            match self.progress(work, &mut seen).await {
                Ok(None) | Ok(Some(Progress::Unsent)) => return Some(true),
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
                        Ok(ended) if &ended == thread_id => {
                            seen.stale = true;
                            break;
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            seen.stale = true;
                            break;
                        }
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

    /// [`AgentHost::wait`] for a thread on this computer.
    async fn wait_here(
        &self,
        work: &AgentWork,
        mut cancel: watch::Receiver<bool>,
        timeout: Duration,
    ) -> AgentEnd {
        let thread_id = &work.thread_id;
        let mut events = self.manager.subscribe_turn_ends();
        let deadline = tokio::time::Instant::now() + timeout;
        let mut interrupted_since: Option<Instant> = None;
        // The turn after which the thread has been idle, and since when.
        let mut idle: Option<(TurnId, Instant)> = None;
        // The answer of a step that only waits for more to happen. Its time
        // running out ends the wait, not the work, which is done.
        let mut answer: Option<String> = None;
        let mut seen = Seen::default();
        loop {
            if *cancel.borrow() {
                return AgentEnd::Cancelled;
            }
            match self.progress(work, &mut seen).await {
                Err(error) => return AgentEnd::Failed(error),
                Ok(None) => return AgentEnd::Failed("The agent's thread was deleted.".into()),
                Ok(Some(Progress::Unsent)) => {
                    return AgentEnd::Failed(
                        "The step's message was removed from the thread's queue before it started."
                            .into(),
                    );
                }
                Ok(Some(Progress::Ended(TurnStatus::Completed, reply))) => {
                    let Some(follow) = work.following() else {
                        return AgentEnd::Replied(reply);
                    };
                    let (tail, wakes) = match &seen.lineage {
                        Some(lineage) => (lineage.tail.clone(), lineage.wakes),
                        None => return AgentEnd::Replied(reply),
                    };
                    let busy = seen
                        .state
                        .as_ref()
                        .is_some_and(|state| state.active.is_some());
                    // A turn of the person's holds back what the step waits
                    // for, so the quiet starts over after it.
                    if busy || idle.as_ref().is_none_or(|(turn, _)| *turn != tail) {
                        idle = Some((tail, Instant::now()));
                    }
                    let since = idle.as_ref().map_or(Duration::ZERO, |(_, at)| at.elapsed());
                    if let Some(quiet) = self.quiet(work, follow, wakes).await
                        && !busy
                        && since >= quiet
                    {
                        return AgentEnd::Replied(reply);
                    }
                    interrupted_since = None;
                    answer = Some(reply);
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
                Ok(Some(Progress::Working)) => {
                    interrupted_since = None;
                    answer = None;
                }
            }
            let recheck = tokio::time::sleep(RECHECK);
            tokio::pin!(recheck);
            // Wake for this thread's turn ending, the periodic re-read, a
            // cancel or the deadline; other threads' events are skipped
            // without reading anything.
            loop {
                tokio::select! {
                    event = events.recv() => match event {
                        Ok(ended) if &ended == thread_id => {
                            seen.stale = true;
                            break;
                        }
                        Ok(_) => {}
                        Err(broadcast::error::RecvError::Lagged(_)) => {
                            seen.stale = true;
                            break;
                        }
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
                    _ = tokio::time::sleep_until(deadline) => {
                        return answer.map_or(AgentEnd::TimedOut, AgentEnd::Replied);
                    }
                }
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::Usage;

    /// The work of a step that created its thread.
    fn lineage(events: &[Event]) -> Option<Lineage> {
        super::lineage(events, None, None)
    }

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

    #[tokio::test]
    async fn stored_lineage_agrees_with_full_replay_after_a_resume_and_a_later_turn() {
        use crate::journal::{Journal, SqliteJournal};
        let journal = SqliteJournal::in_memory().await.unwrap();
        let id = ThreadId::new("th_step");
        let events = log(vec![
            typed("earlier").to_vec(),
            vec![
                said("earlier", "old"),
                ended("earlier", TurnStatus::Completed),
            ],
            opened("mine", "step".into()).to_vec(),
            vec![ended("mine", TurnStatus::Interrupted)],
            opened("resume", resume_item_id(&turn("resume"))).to_vec(),
            vec![
                said("resume", "done"),
                ended("resume", TurnStatus::Completed),
            ],
            typed("other").to_vec(),
            vec![error("failed"), ended("other", TurnStatus::Failed)],
        ]);
        journal.append_wire(&id, &events).await.unwrap();
        for opener in [None, Some("step"), Some("missing"), Some("item_user_other")] {
            assert_eq!(
                stored_lineage(journal.recovery_reader().unwrap(), &id, opener, None)
                    .await
                    .unwrap(),
                super::lineage(&events, opener, None)
            );
        }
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
                wakes: 0,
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
                wakes: 0,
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

    #[test]
    fn a_continued_thread_is_followed_from_the_steps_own_message() {
        let opener = client_item_id("workflow-1-0");
        let before = log(vec![
            typed("t1").into(),
            vec![said("t1", "old"), ended("t1", TurnStatus::Completed)],
        ]);
        assert_eq!(super::lineage(&before, Some(&opener), None), None);
        let events = log(vec![
            before,
            opened("t2", opener.clone()).into(),
            vec![ended("t2", TurnStatus::Interrupted)],
            opened("t3", restart_continue_item_id(&turn("t2"))).into(),
            vec![said("t3", "new"), ended("t3", TurnStatus::Completed)],
            typed("t4").into(),
        ]);
        let found = super::lineage(&events, Some(&opener), None).expect("the step's turn");
        assert_eq!(found.tail, turn("t3"));
        assert_eq!(found.ended, Some((TurnStatus::Completed, "new".to_owned())));
        assert!(!found.latest);
    }

    #[test]
    fn a_message_sent_into_a_running_turn_is_answered_by_that_turn() {
        let opener = client_item_id("workflow-1-0");
        let events = log(vec![
            typed("t1").into(),
            vec![
                opened("t1", opener.clone())[0].clone(),
                said("t1", "both"),
                ended("t1", TurnStatus::Completed),
            ],
        ]);
        let found = super::lineage(&events, Some(&opener), None).expect("the turn");
        assert_eq!(found.tail, turn("t1"));
        assert_eq!(
            found.ended,
            Some((TurnStatus::Completed, "both".to_owned()))
        );
    }

    #[test]
    fn only_the_wakes_a_step_waits_for_are_its_turns() {
        let follow = |pull_request, background| Follow {
            pull_request,
            background,
            quiet: Duration::from_secs(60),
        };
        // A pull request wake after the person's own turn, then a turn the
        // harness started by itself.
        let events = log(vec![
            typed("t1").into(),
            vec![ended("t1", TurnStatus::Completed)],
            typed("t2").into(),
            vec![ended("t2", TurnStatus::Completed)],
            opened("t3", "item_wake_pr_1".into()).into(),
            vec![said("t3", "green"), ended("t3", TurnStatus::Completed)],
            vec![
                opened("t4", String::new())[1].clone(),
                said("t4", "built"),
                ended("t4", TurnStatus::Completed),
            ],
            typed("t5").into(),
        ]);
        let tail = |follow| {
            let found = super::lineage(&events, None, follow).expect("a lineage");
            (found.tail, found.wakes)
        };
        assert_eq!(tail(None), (turn("t1"), 0));
        assert_eq!(tail(Some(follow(true, false))), (turn("t3"), 1));
        assert_eq!(tail(Some(follow(false, true))), (turn("t4"), 1));
        assert_eq!(tail(Some(follow(true, true))), (turn("t4"), 2));
    }
}
