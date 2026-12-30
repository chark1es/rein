//! Durable daemon journal.
//!
//! `rein-core` owns the domain event log (lifecycle events) and the per-thread
//! sequence numbers of ADR-003. The daemon additionally stores the **projected
//! wire events** so a reconnecting client can replay exactly what it missed,
//! including streamed `MessageDelta` frames that are not part of the lifecycle
//! state machine. Both tables live in the same SQLite file and therefore in the
//! same cache the relay will eventually mirror.
//!
//! Sequence numbers here are daemon-global and strictly increasing, which is
//! what a client subscribed to several threads needs. `GetThread` replays by
//! that global sequence and filters one thread.

use std::collections::{BTreeMap, HashMap, HashSet};
use std::sync::atomic::{AtomicU64, Ordering};

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rein_core::{
    EventStore, SqliteEventStore, StoreError, StoreSpace, ThreadEvent, ThreadState, apply_all,
};
use rein_protocol::{
    Event, ForgeKind, ForgeRepoRef, FsTurnChanges, HarnessKind, HostId, Item, RuntimeMode,
    ScheduleDestination, ScheduleRun, ScheduleRunOutcome, ScheduleSpec, ScheduleTask,
    ScheduleTaskId, SubagentId, ThreadId, TurnId, Usage, WorktreeRequest,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use sqlx::{Row, SqlitePool};

use crate::issue_links::IssueLinkRecord;
use crate::pr_links::{PrLinkEnd, PrLinkOutcome, PrLinkRecord, StoredPrWatch};

mod headers;
pub(crate) mod upkeep;

/// The answer a send under a client message id got, kept with the append
/// that accepted it (ADR-093).
///
/// A resend of the same id is answered with exactly this, across a daemon
/// restart and after the message left the queue, so it is never appended
/// twice and never gets a different answer.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SendReceipt {
    /// The id the client chose.
    pub client_message_id: String,
    /// The turn the answer named.
    pub turn_id: TurnId,
    /// The answer's sequence: the last event of the accepting append.
    pub seq: u64,
    /// The queue row the send created, when it waited.
    pub queued_message_id: Option<rein_protocol::QueuedMessageId>,
    /// Whether the text reached the turn without its row being recorded.
    pub unrecorded: bool,
    /// When the send was accepted, on the daemon's clock. The receipt is
    /// kept for [`SEND_RECEIPT_TTL`] from here.
    pub recorded_at: DateTime<Utc>,
}

/// How long a send receipt is kept. A client gives up resending long before.
pub const SEND_RECEIPT_TTL: chrono::TimeDelta = chrono::TimeDelta::hours(24);

/// Where a thread's current title came from.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub enum TitleSource {
    /// The first prompt line, or the workspace folder name.
    #[default]
    Prompt,
    /// Written by the configured title model.
    Generated,
    /// Typed by the person; never replaced automatically.
    Renamed,
}

impl TitleSource {
    /// The stored spelling.
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Prompt => "prompt",
            Self::Generated => "generated",
            Self::Renamed => "renamed",
        }
    }

    /// Reads a stored spelling, defaulting to the prompt-derived title.
    pub fn parse(value: &str) -> Self {
        match value {
            "generated" => Self::Generated,
            "renamed" => Self::Renamed,
            _ => Self::Prompt,
        }
    }
}

/// The git registration a thread's linked worktree had when it was created.
///
/// A rewind verifies this at restore time: a moved worktree whose old path now
/// holds a different checkout must never receive its files.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct WorktreeIdentity {
    /// The checkout's own git dir (`rev-parse --git-dir`).
    pub git_dir: String,
    /// The repository's common git dir (`rev-parse --git-common-dir`).
    pub common_dir: String,
}

/// What was checked out in the worktree rein made for a thread, the last time
/// rein looked (ADR-264).
///
/// When the folder is removed, this is all that says which branch to check out
/// there again: clearing a worktree also forgets its row in Settings.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ThreadCheckout {
    /// The thread's workspace when this was written. An older daemon moves a
    /// thread without knowing this record, which is then about a folder the
    /// thread left, and is not read back.
    #[serde(default)]
    pub path: String,
    /// The repository's common git dir.
    pub common_dir: String,
    /// The branch checked out there; `None` with a detached `HEAD`.
    #[serde(default)]
    pub branch: Option<String>,
    /// The commit checked out there; `None` until a turn has ended.
    #[serde(default)]
    pub head: Option<String>,
    /// The token rein wrote into the worktree's registration when it made it.
    /// It goes with the registration, so it tells this one from another that
    /// git gave the same name or path. `None` when it was not recorded.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub owner: Option<String>,
    /// The token of a restore that began and did not end: written before it
    /// changes anything, and cleared once the checkout is whole, or the person
    /// chose to use what is there as it is. A daemon that was killed meanwhile
    /// lets no agent into a checkout with this token.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub restoring: Option<String>,
    /// Whether the code came from a fork's pull request, so nothing of it runs
    /// by itself (ADR-266); `false` once the person ran its setup. `None` when
    /// it was not recorded: ask [`ThreadMeta::has_foreign_code`].
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub foreign: Option<bool>,
    /// When the worktree was made, in a row from before its token was
    /// recorded: it tells which token is this thread's. Gone once that is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub minted: Option<crate::worktrees::ownership::Minted>,
}

impl ThreadCheckout {
    /// This checkout with whose code it is taken from `known`. Without that,
    /// only a mark of git's can tell that it is a stranger's.
    #[must_use]
    pub fn of_same_code(self, known: Option<&Self>) -> Self {
        Self {
            foreign: known.and_then(|known| known.foreign).or(self.foreign),
            ..self
        }
    }
}

/// The provider's own id for one delivered prompt.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct ProviderTurnRecord {
    /// Codex's provider turn id.
    #[serde(default)]
    pub turn_id: Option<String>,
    /// Claude Code's uuid for the assistant message before the prompt.
    #[serde(default)]
    pub last_message_id: Option<String>,
    /// The provider session that recorded this boundary.
    ///
    /// A boundary only truncates the history of the session that produced it.
    /// A record from an older spelling of this row has none, and is read as
    /// "not native": a handoff is safer than pairing the id with a session
    /// that never saw it.
    #[serde(default)]
    pub provider_session: Option<String>,
}

/// An explicit change to the provider boundaries in this write (ADR-300).
/// A live thread and a row read from disk always carry `Unchanged`.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub enum ProviderTurns {
    /// Leave the durable boundaries alone, even on a cold row cache.
    #[default]
    Unchanged,
    /// One provider accepted a prompt.
    Accepted(TurnId, ProviderTurnRecord),
    /// A rewind or a context handoff discarded these turns.
    Remove(Vec<TurnId>),
    /// Import or repair a complete set, including an empty one.
    Replace(BTreeMap<String, ProviderTurnRecord>),
}

/// How full a thread's context was at its latest usable reading.
///
/// It only moves forward: a request that reported its prompt count replaces
/// it, and so does a compaction (which may leave it far smaller). A request
/// that reports no prompt count never reaches it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContextReading {
    /// Tokens the conversation held.
    pub tokens: u64,
    /// The window the harness reported for `model`, when it did.
    #[serde(default)]
    pub window: Option<u64>,
    /// What measured it.
    #[serde(default)]
    pub source: rein_harness::ContextSource,
    /// The model the reading was taken on; its window does not carry over to
    /// another model.
    #[serde(default)]
    pub model: String,
    /// When it was taken.
    pub at: DateTime<Utc>,
}

/// The fence and receipt metadata live in the same transaction as their thread.
#[derive(Clone, Debug, Default, PartialEq, serde::Serialize, serde::Deserialize)]
#[serde(try_from = "StoredMoves")]
pub struct ThreadMoves {
    /// Public source state. Never reset a fence on a decoding error.
    pub outgoing: Option<rein_protocol::ComputerMove>,
    /// Only after this commit may the peer be asked to publish.
    pub confirming: bool,
    /// Destination project, independent of later moves of this thread.
    pub project: Option<String>,
}

#[derive(serde::Deserialize)]
struct StoredMoves {
    outgoing: Option<rein_protocol::ComputerMove>,
    confirming: Option<bool>,
    project: Option<String>,
}

impl TryFrom<StoredMoves> for ThreadMoves {
    type Error = &'static str;

    fn try_from(stored: StoredMoves) -> Result<Self, Self::Error> {
        if stored.outgoing.is_some() && stored.confirming.is_none() {
            return Err("missing move confirmation fence");
        }
        let confirming = stored.confirming.unwrap_or(false);
        if confirming
            && !stored
                .outgoing
                .as_ref()
                .is_some_and(|attempt| attempt.phase == rein_protocol::MovePhase::Departing)
        {
            return Err("only a departing move can await confirmation");
        }
        Ok(Self {
            outgoing: stored.outgoing,
            confirming,
            project: stored.project,
        })
    }
}

#[test]
fn a_move_fence_cannot_be_inferred_from_partial_data() {
    let mut row = serde_json::json!({"outgoing": {
        "id":"attempt","computer":"host_a","name":"A","project_id":"p","phase":{"state":"departing"}
    }});
    let decode = |row: &serde_json::Value| serde_json::from_value::<ThreadMoves>(row.clone());
    assert!(decode(&row).is_err());
    for confirming in [false, true] {
        row["confirming"] = confirming.into();
        assert_eq!(decode(&row).unwrap().confirming, confirming);
    }
    row["outgoing"]["phase"]["state"] = "pending".into();
    assert!(decode(&row).is_err());
    row["outgoing"] = serde_json::Value::Null;
    assert!(decode(&row).is_err());
    assert_eq!(
        decode(&serde_json::json!({})).unwrap(),
        ThreadMoves::default()
    );
}

/// Ownership retained when the thread cannot be restored (ADR-302).
/// These facts can veto an operation. They never authorise one.
#[derive(Debug)]
pub struct QuarantinedThread {
    pub(crate) id: ThreadId,
    pub(crate) start_id: Option<String>,
    pub(crate) workspace: Option<String>,
    pub(crate) project: Result<Option<String>, ()>,
    pub(crate) parent: Result<Option<ThreadId>, ()>,
    pub(crate) references: Vec<ThreadId>,
    pub(crate) delegated: bool,
    pub(crate) lifecycle_error: bool,
    pub(crate) title: Option<String>,
    /// Known messages alone. Even an empty queue cannot prove that no
    /// replies, restart continuations or other work remain due.
    pub(crate) queued: Option<usize>,
    pub(crate) claimed: Option<usize>,
    /// Independent evidence from the subagent database, attached once
    /// while the supervisor restores its records.
    pub(crate) run: std::sync::OnceLock<HeldRun>,
}

#[derive(Debug)]
pub(crate) struct HeldRun {
    pub parent: ThreadId,
    pub active: bool,
    pub stop_owed: bool,
    pub wake_owed: bool,
}

impl From<&ThreadMeta> for QuarantinedThread {
    fn from(meta: &ThreadMeta) -> Self {
        Self {
            id: meta.thread_id.clone(),
            start_id: meta.start_id.clone(),
            workspace: Some(meta.workspace_path.clone()),
            project: Ok(meta.project_path()),
            parent: Ok(meta
                .parent_thread_id
                .clone()
                .or_else(|| meta.side_chat_of.clone())),
            lifecycle_error: true,
            title: Some(meta.title.clone()),
            delegated: meta.parent_thread_id.is_some(),
            references: meta
                .forked_from
                .iter()
                .map(|fork| fork.thread_id.clone())
                .chain(meta.side_chat_of.iter().cloned())
                .chain(meta.moves.outgoing.iter().filter_map(|m| match &m.phase {
                    rein_protocol::MovePhase::Departed { thread_id } => Some(thread_id.clone()),
                    _ => None,
                }))
                .collect(),
            queued: Some(meta.queued.len()),
            claimed: Some(meta.claimed.len()),
            run: Default::default(),
        }
    }
}

impl QuarantinedThread {
    pub(crate) fn owes_parent(&self) -> bool {
        self.run
            .get()
            .is_none_or(|run| run.active || run.stop_owed || run.wake_owed)
            || self.queued != Some(0)
            || self.claimed != Some(0)
    }

    fn read(id: ThreadId, row: &sqlx::sqlite::SqliteRow) -> Self {
        fn read<T: serde::de::DeserializeOwned>(
            row: &sqlx::sqlite::SqliteRow,
            name: &str,
        ) -> Result<Option<T>, ()> {
            row.try_get::<Option<&str>, _>(name)
                .map_err(|_| ())?
                .map(serde_json::from_str)
                .transpose()
                .map_err(|_| ())
        }
        let project = || -> Result<_, ()> {
            Ok(read::<ImportedOrigin>(row, "imported_json")?
                .and_then(|v| v.project_path)
                .or(read::<ThreadMoves>(row, "moves_json")?.and_then(|v| v.project))
                .or(read::<ForkOrigin>(row, "forked_json")?.and_then(|v| v.project_path)))
        };
        Self {
            id,
            start_id: row.try_get::<Option<String>, _>("start_id").ok().flatten(),
            workspace: row.try_get("workspace_path").ok(),
            project: project(),
            parent: row
                .try_get::<Option<String>, _>("parent_thread_id")
                .and_then(|parent| {
                    row.try_get::<Option<String>, _>("side_chat_of")
                        .map(|side| parent.or(side))
                })
                .map(|id| id.map(ThreadId::new))
                .map_err(|_| ()),
            lifecycle_error: false,
            title: row.try_get("title").ok(),
            delegated: !matches!(
                row.try_get::<Option<String>, _>("parent_thread_id"),
                Ok(None)
            ),
            references: [
                ("forked_json", "/thread_id"),
                ("moves_json", "/outgoing/phase/thread_id"),
            ]
            .into_iter()
            .filter_map(|(field, path)| {
                let value = read::<serde_json::Value>(row, field).ok()??;
                Some(ThreadId::new(value.pointer(path)?.as_str()?))
            })
            .chain(
                row.try_get::<Option<String>, _>("side_chat_of")
                    .ok()
                    .flatten()
                    .map(ThreadId::new),
            )
            .collect(),
            queued: read::<Vec<StoredQueuedMessage>>(row, "queued_json")
                .ok()
                .flatten()
                .map(|v| v.len()),
            run: Default::default(),
            claimed: read::<Vec<QueuedClaim>>(row, "claimed_json")
                .ok()
                .flatten()
                .map(|v| v.len()),
        }
    }
}

#[test]
fn a_finished_child_only_holds_work_that_it_still_owes() {
    let mut row = QuarantinedThread::from(&ThreadMeta::for_tests(
        ThreadId::new("kid"),
        HostId::new("local"),
        HarnessKind::Codex,
        Utc::now(),
    ));
    row.run
        .set(HeldRun {
            parent: ThreadId::new("parent"),
            active: false,
            stop_owed: false,
            wake_owed: false,
        })
        .unwrap();
    assert!(!row.owes_parent());
    row.run.get_mut().unwrap().stop_owed = true;
    assert!(row.owes_parent());
    row.run.get_mut().unwrap().stop_owed = false;
    row.queued = None;
    assert!(row.owes_parent());
}

/// Everything the daemon needs to rebuild a thread row without replaying it.
#[derive(Clone, Debug, PartialEq)]
pub struct ThreadMeta {
    /// Thread id.
    pub thread_id: ThreadId,
    /// Thread that delegated this one, when this is a subagent child.
    pub parent_thread_id: Option<ThreadId>,
    /// Subagent record this child belongs to, when it is one.
    pub subagent_id: Option<SubagentId>,
    /// Host running the harness.
    pub host: HostId,
    /// Harness adapter.
    pub harness: HarnessKind,
    /// Configured ACP agent instance, when the harness is generic ACP.
    pub agent_id: Option<String>,
    /// Human title, derived from the first prompt.
    pub title: String,
    /// Where the current title came from.
    ///
    /// A generated title only replaces a prompt-derived one, never a name the
    /// person typed, and the origin survives a daemon restart.
    pub title_source: TitleSource,
    /// Absolute workspace path.
    pub workspace_path: String,
    /// The model the person selected: a model id, or the `default`
    /// placeholder for a thread whose model they never touched (the harness
    /// resolves its own configuration at each start). Only this is ever sent
    /// to a harness; what a session reports goes in `reported_model`.
    pub model: String,
    /// The model the thread's last session said it runs when that was not
    /// the selection: an ACP agent's current model on a thread left on its
    /// default, or a resumed agent that kept its own model because its reply
    /// named no catalogue to select from. Cleared when the selection changes.
    /// For display and pricing only: it is never sent back to the harness, so
    /// an untouched thread stays untouched across restarts and resumes.
    pub reported_model: Option<String>,
    /// Whether rein named a reasoning level on the provider conversation
    /// `resume_id` continues. `None` for a row an older daemon wrote, which
    /// named one on every turn. A resumed session restores the harness's
    /// configured level for an untouched thread only when this holds.
    pub effort_named: Option<bool>,
    /// Permission autonomy chosen at creation.
    pub runtime_mode: RuntimeMode,
    /// Reasoning effort in the harness's own vocabulary, when one was chosen.
    ///
    /// Absent in rows written before thread controls; those threads keep the
    /// harness default.
    pub reasoning_effort: Option<String>,
    /// Whether the thread asks for the harness's fast tier.
    pub fast: bool,
    /// Model ids the thread's last session advertised.
    ///
    /// Codex publishes its `model/list` at session start. Keeping the list on
    /// the thread row means a daemon restart does not fall back to the
    /// adapter's static guess: the picker and a new thread on that host start
    /// from what the installed CLI really offers. A new session that reports a
    /// catalogue replaces it; a harness switch clears it.
    pub advertised_models: Vec<String>,
    /// Whether each model the thread's sessions described offers a fast tier.
    ///
    /// The fast tier belongs to the model, not the harness, so the answer is
    /// kept per model id beside `advertised_models`: a session's catalogue
    /// can describe every model it lists, and a restart keeps those answers.
    /// A model with no entry is unknown — never "no tier" and never the
    /// harness's answer for someone else's model.
    pub model_fast: BTreeMap<String, bool>,
    /// Worktree intent recorded at creation.
    pub worktree: Option<WorktreeRequest>,
    /// Whether the thread is a chat (no project, its own chats folder).
    ///
    /// Kept on the row rather than read from the path, so a chat stays a chat
    /// if the chats folder moves later.
    pub chat: bool,
    /// Client start id the thread was created with, when it had one.
    ///
    /// Kept so a client that resends the same start after a daemon restart is
    /// answered with this thread instead of getting a second one.
    pub start_id: Option<String>,
    /// Creation time, used as the initial lifecycle clock.
    pub created_at: DateTime<Utc>,
    /// Cumulative usage.
    pub usage: Usage,
    /// How full the conversation's context was at the latest usable reading
    /// (ADR-079). Written with the row, so a finished thread keeps its meter
    /// across a restart.
    pub context: Option<ContextReading>,
    /// Harness-native session id for resume.
    pub resume_id: Option<String>,
    /// Fingerprint of the configured ACP command line `resume_id` belongs to.
    ///
    /// A different value means the stored session id describes a command the
    /// thread no longer runs, so the next start opens a fresh session.
    pub agent_fingerprint: Option<String>,
    /// A prompt a paused thread still has to deliver.
    ///
    /// A failed write puts its prompt back and the typed limit pauses the
    /// thread; the schedule is what delivers it. Without this record a daemon
    /// restart would forget the prompt and fire the policy's resume prompt
    /// instead, so the person's message would silently turn into "continue".
    pub parked: Option<ParkedPrompt>,
    /// A provider-history rewind the next session start must apply.
    ///
    /// The thread's transcript is already truncated when this is written; it
    /// survives a restart so the provider conversation is truncated too, even
    /// if the daemon stops before the next prompt.
    pub pending_rewind: Option<rein_protocol::PendingRewind>,
    /// The git registration this thread's linked worktree had at creation.
    pub worktree_identity: Option<WorktreeIdentity>,
    /// What to check out at `workspace_path` again when the worktree rein made
    /// there is gone (ADR-264). A fork carries its source's, as it shares the
    /// folder. `None` for a folder rein did not make, and for a row older than
    /// the field until its next turn ends or its worktree is cleared.
    pub checkout: Option<ThreadCheckout>,
    /// The thread started on a pull request, or on code that came from one.
    /// Kept apart from `checkout`, so that a record that is missing or cannot
    /// be read counts as a stranger's code ([`Self::has_foreign_code`]).
    pub on_pull_request: bool,
    /// Boundary edits staged on a copy for one atomic write.
    pub provider_turns: ProviderTurns,

    /// The switch this thread's durable row last committed to.
    ///
    /// A late write from a session the thread has already left (clearing the
    /// handoff flag, say) names the generation it saw. The row only accepts a
    /// change that still matches, so an old write can never undo a later
    /// switch's metadata.
    pub switch_generation: u64,
    /// Messages waiting for the next turn, oldest first.
    ///
    /// Stored with the row so the queue survives a daemon restart in its order,
    /// and so does the ceiling or outside grant each message carries.
    pub queued: Vec<StoredQueuedMessage>,
    /// Messages taken from the queue for a steer into a running turn.
    ///
    /// A claim keeps its payload until delivery is known, so a crash before the
    /// adapter took it, or a refused message whose restore write failed, is
    /// never lost. A delivered claim is only remembered to prove it must not be
    /// sent again.
    pub claimed: Vec<QueuedClaim>,

    /// The saved conversation this thread was imported from, when it was.
    ///
    /// An imported thread starts with no live session. The kept messages, with
    /// their timestamps, are what its first new turn hands to a fresh session
    /// (or a native resume, when the harness can take one).
    pub imported: Option<ImportedOrigin>,
    /// The thread and turn this thread was forked from, when it was.
    ///
    /// A fork is an ordinary thread with its own session, queue, approvals and
    /// schedules; only the lineage is recorded here. Nothing cascades from the
    /// source, so deleting or archiving it never affects the fork.
    pub forked_from: Option<ForkOrigin>,
    /// Whether the next turn must open with a bounded handoff of the journaled
    /// history.
    ///
    /// A harness switch clears the old resume id, so the first turn on the new
    /// harness has no native context to resume. It sends the history instead,
    /// using the same builder and budget as an import fallback. Cleared once the
    /// session accepts the prompt that carried the handoff, so a failed start
    /// does not lose the history a later message needs.
    pub handoff_pending: bool,
    /// Harnesses the thread ran on before its current one, oldest first, each
    /// named once (ADR-112). A row shows them after a provider switch.
    pub previous_harnesses: Vec<HarnessKind>,
    /// The thread this one is a side chat of, when it is one (ADR-112).
    ///
    /// Kept apart from `parent_thread_id`, which names a delegating parent: a
    /// side chat is not a subagent, so stopping or settling its parent leaves
    /// it alone, and the subagent tree never lists it.
    pub side_chat_of: Option<ThreadId>,
    /// What restarts of rein left on this thread (ADR-117): the turn one cut
    /// short, the newest continuation rein started, and the thread's own
    /// opt-out from continuing on its own.
    pub restart: RestartRecord,
    /// The thread group this thread is in (ADR-145), with when it joined.
    pub group: Option<rein_protocol::ThreadGroupRef>,
    /// The thread's goal (ADR-144), kept until the person clears it.
    pub goal: Option<rein_protocol::ThreadGoal>,
    /// Commands for the harness's own goal (a `/goal clear`) still to reach
    /// it, oldest first (ADR-144). They are not queue rows: no queue edit can
    /// move, drop or send one, and every path that starts a turn on the
    /// thread runs them first.
    pub goal_controls: Vec<StoredQueuedMessage>,
    /// Move state (ADR-176).
    pub moves: ThreadMoves,
    /// What the thread's provider conversation was given of the person's
    /// instructions (ADR-242). Empty for a row from before it: unknown.
    pub instructions: crate::instructions::InstructionDelivery,
}

/// Saved in the append that starts a turn. The tuple always includes the
/// ceiling, even when explicitly uncapped. An older record has no tuple.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct TurnAuthority(
    pub rein_protocol::TurnId,
    pub Option<rein_protocol::RuntimeMode>,
    pub Option<rein_protocol::WorkGrant>,
);

/// What restarts of rein left on a thread (ADR-117).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
pub struct RestartRecord {
    /// Whose work a continuation of the last start still is.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub authority: Option<TurnAuthority>,
    /// A recovered queue row owns delivery of this turn. Even a restart
    /// during recovery must never offer its pending transcript item too.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub returned_to_queue: Option<rein_protocol::TurnId>,
    /// Stop keeps the queue paused across daemon restarts (ADR-182), and so
    /// does a second turn in a row that failed without working (ADR-251).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub queue_held: bool,
    /// When the person last pressed Stop on the thread, until they next send
    /// it a message: rein starts nothing there on its own meanwhile, so a
    /// subagent's news that comes due then is dropped (ADR-225).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub stopped_at: Option<DateTime<Utc>>,
    /// The turn a restart cut short, while it waits to continue.
    ///
    /// Cleared in the append that starts the thread's next turn, whichever
    /// turn that is, so a continuation can never be sent after the person
    /// moved on, and never twice.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub interrupted: Option<InterruptedTurn>,
    /// The newest continuation rein started, so a turn that keeps getting cut
    /// short stops continuing on its own (T3 Code stops after three).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub continued: Option<ContinuedTurn>,
    /// The person opted this thread out of continuing on its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub opt_out: bool,
    /// The side question, source and optional turn behind this start id.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub side_question: Option<[u8; 32]>,
}

/// A turn a restart cut short (ADR-117).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct InterruptedTurn {
    /// The interrupted question that can be answered in a new message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub question_id: Option<String>,
    /// The turn.
    pub turn_id: rein_protocol::TurnId,
    /// When the daemon stopped it, or found it after a crash.
    pub at: DateTime<Utc>,
    /// How the daemon went away.
    pub cause: RestartCause,
    /// How many restarts in a row cut this work short: 1 for an ordinary
    /// turn, one more than its source for a continuation that was itself cut
    /// short.
    pub chain: u32,
    /// Something only the person can answer was waiting (an approval or a
    /// question), so rein does not continue it on its own.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub awaiting_person: bool,
}

/// How the daemon went away under a running turn.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum RestartCause {
    /// A planned stop: an update, a quit, a service restart or a reboot.
    Stopped,
    /// The daemon did not stop cleanly; the next start found the turn open.
    Crashed,
}

/// A continuation rein started for a cut-short turn (ADR-117).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct ContinuedTurn {
    /// The continuation's own turn.
    pub turn_id: rein_protocol::TurnId,
    /// The chain of the turn it continued.
    pub chain: u32,
    /// When it started.
    pub at: DateTime<Utc>,
}

impl ThreadMeta {
    /// Whether the code in the thread's folder is a stranger's: no hook,
    /// submodule or project setup of it runs until the person asks for it
    /// (ADR-266). A pull request's thread whose record does not say counts.
    pub fn has_foreign_code(&self) -> bool {
        self.checkout
            .as_ref()
            .and_then(|checkout| checkout.foreign)
            .unwrap_or(self.on_pull_request)
    }

    /// Whether a session or a command in the thread's folder has to do without
    /// what the code there would configure or run: the thread's record says it
    /// is a stranger's, or git's record of the checkout does. A few small
    /// file reads.
    pub fn works_on_foreign_code(&self) -> bool {
        self.has_foreign_code()
            || crate::worktrees::git::is_held(std::path::Path::new(&self.workspace_path))
    }

    /// The person ran the setup of the code in the thread's folder.
    pub(crate) fn trust_code(&mut self) {
        match self.checkout.as_mut() {
            Some(checkout) => checkout.foreign = Some(false),
            None => self.on_pull_request = false,
        }
    }

    /// The original project when this conversation runs in a separate checkout.
    pub(crate) fn project_path(&self) -> Option<String> {
        self.project_path_ref().map(str::to_owned)
    }

    pub(crate) fn project_path_ref(&self) -> Option<&str> {
        self.imported
            .as_ref()
            .and_then(|imported| imported.project_path.as_deref())
            .or(self.moves.project.as_deref())
            .or_else(|| {
                self.forked_from
                    .as_ref()
                    .and_then(|forked| forked.project_path.as_deref())
            })
    }

    /// A minimal row for unit tests.
    #[cfg(test)]
    pub(crate) fn for_tests(
        thread_id: ThreadId,
        host: HostId,
        harness: HarnessKind,
        created_at: DateTime<Utc>,
    ) -> Self {
        Self {
            thread_id,
            parent_thread_id: None,
            subagent_id: None,
            host,
            harness,
            agent_id: None,
            title: "test".into(),
            title_source: TitleSource::Prompt,
            workspace_path: "/tmp/work".into(),
            model: "test-model".into(),
            reported_model: None,
            effort_named: Some(false),
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            advertised_models: Vec::new(),
            model_fast: Default::default(),
            worktree: None,
            created_at,
            usage: Usage::default(),
            context: None,
            resume_id: None,
            agent_fingerprint: None,
            parked: None,
            pending_rewind: None,
            worktree_identity: None,
            checkout: None,
            on_pull_request: false,
            provider_turns: Default::default(),
            queued: Vec::new(),
            claimed: Vec::new(),
            imported: None,
            forked_from: None,
            handoff_pending: false,
            switch_generation: 0,
            chat: false,
            start_id: None,
            previous_harnesses: Vec::new(),
            side_chat_of: None,
            restart: RestartRecord::default(),
            group: None,
            goal: None,
            goal_controls: Vec::new(),
            instructions: Default::default(),
            moves: Default::default(),
        }
    }

    /// The fast answer for the row's current model, when a session described it.
    ///
    /// `None` means genuinely unknown — no session has described this model —
    /// so the client hides the row instead of borrowing the harness's answer
    /// for a model it never ran.
    pub fn fast_available(&self) -> Option<bool> {
        self.model_fast.get(self.running_model()).copied()
    }

    /// The model the thread runs, as far as the daemon knows: what its last
    /// session reported running instead of the selection, else the selection.
    pub fn running_model(&self) -> &str {
        self.reported_model.as_deref().unwrap_or(&self.model)
    }

    /// Records the fast answers one session's catalogue reported.
    ///
    /// `current` is the model the session really runs; its own answer is
    /// recorded under that id, so a model picked while the session was
    /// starting never inherits the answer for the model it replaced.
    pub fn record_fast_answers(
        &mut self,
        current: &str,
        fast: Option<bool>,
        fast_by_model: &BTreeMap<String, bool>,
    ) {
        self.model_fast.extend(
            fast_by_model
                .iter()
                .map(|(model, available)| (model.clone(), *available)),
        );
        if let Some(fast) = fast
            && !current.trim().is_empty()
        {
            self.model_fast.insert(current.to_string(), fast);
        }
    }
}

/// The source of a forked thread.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ForkOrigin {
    /// Thread the transcript was copied from.
    pub thread_id: ThreadId,
    /// Last turn copied, inclusive.
    pub turn_id: rein_protocol::TurnId,
    /// The source's sidebar grouping, when it differed from its workspace.
    #[serde(default)]
    pub project_path: Option<String>,
    /// Whether the fork still has one native fork to try on its first start.
    ///
    /// Cleared when a session reports `SessionStarted`, so a later restart
    /// never forks the source again (which would lose turns made in the fork).
    pub native_fork: bool,
    /// The provider's own turn id the fork copies through, inclusive.
    ///
    /// Set only where the adapter can bound a native fork by turn (Codex's
    /// `thread/fork` with `lastTurnId`). It is what keeps the fork at the chosen
    /// turn when the source has moved on since the fork was made.
    #[serde(default)]
    pub provider_turn_id: Option<String>,
}

/// One message waiting for a thread's next turn, with the identity of the work
/// it does.
///
/// The queue outlives the request that filled it, so this stores the sender's
/// permission ceiling and, for an outside grant, the token family that asked.
/// The family is daemon-internal: a client only ever sees the
/// [`rein_protocol::QueuedMessage`] half, which the flatten keeps stored rows
/// shaped like the wire message.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct StoredQueuedMessage {
    /// Guards for unedited automatic PR notifications (ADR-312).
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub pr_news: Vec<crate::pr_links::PrNews>,
    /// The message as a client sees it.
    #[serde(flatten)]
    pub message: rein_protocol::QueuedMessage,
    /// The permission ceiling the sender attached to this message, if any.
    ///
    /// It survives a restart with the message, so a supervised prompt is not
    /// promoted at a more permissive mode just because the daemon restarted.
    #[serde(default)]
    pub ceiling: Option<rein_protocol::RuntimeMode>,
    /// The outside grant whose work this message does, when one sent it.
    ///
    /// Re-checked when the message is delivered, so work asked for under a
    /// family that was revoked while it waited never runs.
    #[serde(default)]
    pub grant: Option<rein_protocol::WorkGrant>,
    /// The transcript item id this message must be journaled under, if any.
    ///
    /// A guest Send names its request's id. The row keeps it, so a prompt that
    /// waits in the queue and is promoted later is journaled under the same id
    /// and recovery can still answer the guest from the journal.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub item_id: Option<String>,
    /// Sent by rein on the owner's behalf (a scheduled fire or a pull-request
    /// watch wake), not typed by the person (ADR-056).
    ///
    /// A promoted or sent-now row records its message with this source, so it
    /// never ends a snooze; and settling cancels these rows instead of
    /// refusing, as T3 Code cancels automatic queued runs. Rows written
    /// before this field are the person's.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub automatic: bool,
    /// A run the computer that owns this peer child started (ADR-157): its
    /// turn replaces the thread's peer binding with `grant` (or clears it
    /// when the run carries none) as it starts, because that computer
    /// checked the run itself. Rows written before this field never do.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub replaces_binding: bool,
    /// The scheduled task whose run this message is (ADR-268), with what the
    /// task asks its turn to run on. Rows written before this field, and
    /// every other message, name none.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub scheduled: Option<ScheduledRun>,
}

/// An opaque, nonzero token that survives a JavaScript round trip. After
/// restoring a backup even the clock and the previous token can both repeat.
pub(crate) fn next_queue_row_revision(previous: u64) -> u64 {
    loop {
        let token = rand::random::<u64>() >> 11;
        if token != 0 && token != previous {
            return token;
        }
    }
}

impl StoredQueuedMessage {
    /// Trying a possibly delivered row again needs a decision made after
    /// seeing its warning, even when the words have not changed.
    pub(crate) fn set_delivery_unknown(&mut self, unknown: bool) {
        if self.message.delivery_unknown != unknown {
            self.message.delivery_unknown = unknown;
            self.message.revision = next_queue_row_revision(self.message.revision);
        }
    }
}

/// One run of a scheduled task that continues a thread (ADR-268).
///
/// A run can wait behind somebody else's turn and messages, so it names its
/// task, which keeps to one waiting run, and carries the task's model, effort
/// and speed: the thread takes them when the run's own turn starts, and the
/// work ahead of it runs as it was sent.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ScheduledRun {
    /// The harness and ACP agent the task selected. Absent on old queue rows.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub provider: Option<(HarnessKind, Option<String>)>,
    /// The task.
    pub task_id: ScheduleTaskId,
    /// The model the run asks for.
    pub model: String,
    /// The effort the task names; none leaves the thread's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub reasoning_effort: Option<String>,
    /// The fast tier the task names; none leaves the thread's own.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub fast: Option<bool>,
}

/// One message taken from the queue to steer into a running turn.
///
/// The claim is written before the adapter sees the text and removed only once
/// the outcome is known: a message that never reached the turn goes back to the
/// queue at startup, one the adapter definitely refused is restored, and one it
/// took (or may have taken) is never sent a second time.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct QueuedClaim {
    /// The message exactly as it waited in the queue, with its ceiling and grant.
    pub message: StoredQueuedMessage,
    /// The queue position it waited in, so a restore puts it back where it was.
    pub index: u32,
    /// The turn it was claimed for.
    pub turn_id: rein_protocol::TurnId,
    /// What is known about its delivery.
    pub state: QueuedClaimState,
    /// Whether this claim is the turn's own promoted prompt, not a steer.
    ///
    /// A promoted prompt's claim is what recovery uses when the daemon stops
    /// between removing the queue row and handing the text to the adapter. A
    /// steer's claim is kept for its message alone, so the two are told apart:
    /// settling a turn drops its promoted claim but never an unclear steer's.
    #[serde(default)]
    pub promoted: bool,
    /// Whether the message waited in the thread's queue before it was claimed.
    ///
    /// An ordinary send to an idle thread also writes a claim, but its prompt is
    /// already the turn's journaled user item: a `claimed` one (the adapter was
    /// never called) is dropped at startup instead of being queued again. A
    /// `sending` one still becomes the visible unsure row, because the adapter
    /// may have taken it and the transcript cannot say.
    ///
    /// An older daemon wrote no such field, and every promoted prompt it wrote
    /// a claim for came from the queue, so a missing one must read back as a
    /// promotion: treating it as an ordinary send would drop the only copy.
    #[serde(default = "claim_from_queue_default")]
    pub from_queue: bool,
}

/// The value `from_queue` had before the field was recorded.
fn claim_from_queue_default() -> bool {
    true
}

/// What a [`QueuedClaim`] knows about its message's delivery.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum QueuedClaimState {
    /// Written down, but the adapter has not been called yet.
    ///
    /// On startup this is known not to have reached the turn, so it goes back
    /// to the queue rather than being dropped.
    Claimed,
    /// The adapter call has started, so delivery is unknown.
    ///
    /// A restart keeps the payload and shows it as a row that may have been
    /// delivered. It is never sent automatically again, and the person can
    /// resend or discard it.
    Sending,
    /// The adapter took the message.
    ///
    /// A restart never delivers it again.
    Delivered,
    /// The adapter definitely refused it and its queue row still has to be put
    /// back. A startup restores it.
    Refused,
}

/// The saved conversation a thread was imported from.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ImportedOrigin {
    /// Which harness saved it.
    pub source: rein_protocol::ImportSource,
    /// Transcript file it came from (read-only).
    pub source_path: String,
    /// Harness-native session id, when the transcript records one.
    pub session_id: Option<String>,
    /// The checkout the conversation belongs to, when it differed from the
    /// working directory it ran in (a linked worktree or a subdirectory).
    ///
    /// The working directory stays what a native resume needs; this is only
    /// the sidebar's grouping, saved so it survives a restart.
    #[serde(default)]
    pub project_path: Option<String>,
    /// Whether the thread's one native resume has not been spent yet.
    ///
    /// Cleared when the first session starts: after that the thread has a live
    /// conversation of its own, and its handoff must not replay the imported
    /// messages over the turns made in rein.
    pub native_resume: bool,
}

impl ImportedOrigin {
    /// A Codex import for unit tests.
    #[cfg(test)]
    pub(crate) fn for_tests() -> Self {
        Self {
            source: rein_protocol::ImportSource::Codex,
            source_path: "/tmp/rollout.jsonl".into(),
            session_id: None,
            project_path: None,
            native_resume: false,
        }
    }
}

/// One message of a thread's visible history.
///
/// Read back from the journaled items when a handoff needs it, so the imported
/// origin does not hold a second copy of the transcript.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct ImportedMessage {
    /// Who authored it.
    pub role: rein_protocol::MessageRole,
    /// Text, already redacted before it reached the journal.
    pub text: String,
    /// When it was written in the source conversation.
    pub at: DateTime<Utc>,
}

/// One visible record of a journaled turn, in the order it was shown.
///
/// The transcript is not only messages: a tool call, a plan, an error row and
/// a usage-limit row are all durable records a fork must carry, and an
/// assistant reply that was still streaming when the daemon stopped exists
/// only as deltas.
#[derive(Clone, Debug, PartialEq)]
pub enum JournaledItem {
    /// A completed stream item: a message with its attachments, a tool call or
    /// a delegated row.
    Item {
        /// The item exactly as the transcript showed it.
        item: Item,
        /// When it was authored in the conversation it came from.
        at: DateTime<Utc>,
    },
    /// A tool call's own update, when the harness journaled it that way.
    ToolCall {
        /// The call's latest state at that point.
        tool_call: rein_protocol::ToolCall,
    },
    /// The turn's plan, as last published.
    Plan {
        /// Every step, in the agent's order.
        entries: Vec<rein_protocol::PlanStep>,
    },
    /// A session notice carried into a fork without turning it into an error.
    SystemNotice {
        /// What the harness reported.
        message: String,
        /// When it was shown.
        at: DateTime<Utc>,
    },
    /// A failure the turn showed as its own row.
    Error {
        /// What happened.
        message: String,
        /// What to do about it.
        hint: Option<String>,
        /// Whether a retry is safe.
        retryable: bool,
        /// When it was shown.
        at: DateTime<Utc>,
    },
    /// A usage-limit row.
    Limit {
        /// When the provider resets, if the row knew.
        reset_at: Option<DateTime<Utc>>,
        /// Whether auto-resume was armed.
        auto_resume: bool,
        /// When it was shown.
        at: DateTime<Utc>,
    },
}

/// One turn as the journal recorded it, in first-seen order.
#[derive(Clone, Debug, PartialEq)]
pub struct JournaledTurn {
    /// The turn's id.
    pub turn_id: rein_protocol::TurnId,
    /// When the turn started, when the journal recorded it.
    pub started_at: Option<DateTime<Utc>>,
    /// Every visible record, oldest first.
    pub items: Vec<JournaledItem>,
    /// The journal sequence of each entry in `items`, in the same order.
    ///
    /// A queued prompt's row is written when the message arrives, long before
    /// the turn it belongs to starts, so the sequence — not the turn list — is
    /// what keeps a copy in the order the source showed.
    pub item_seqs: Vec<u64>,
    /// The journal sequence of the turn's own `TurnStarted`, when recorded.
    pub started_seq: Option<u64>,
    /// The journal sequence of its `TurnCompleted`, when recorded.
    pub completed_seq: Option<u64>,
    /// Whether an older journal's queued prompt was shown before this turn and
    /// never became a turn of its own.
    ///
    /// Such a prompt cannot be copied with any turn, so a fork at this turn or
    /// any later one is refused rather than shown a transcript the source did
    /// not have.
    pub lost_prompt: bool,
    /// How the turn finished, when it reported a completion.
    ///
    /// An imported transcript's history has none: it was already finished when
    /// it was written.
    pub status: Option<rein_protocol::TurnStatus>,
    /// The usage its completion reported, when it did.
    pub usage: Option<Usage>,
    /// The files it changed, when its completion reported them.
    pub changes: Option<FsTurnChanges>,
    /// Whether these records were copied from a finished conversation.
    ///
    /// An imported or forked turn carries explicit times on its messages and
    /// has no completion row of its own; a live turn's records are journaled as
    /// they happen. It is what tells a host-lost live turn from history when a
    /// fork has to name a status for a turn that never completed.
    pub copied: bool,
    /// The provider's own turn id, when the adapter reported one.
    ///
    /// A native fork that can copy through a named turn uses it.
    pub native_turn_id: Option<String>,
    /// The item ids in `items` that are steers written into the running turn.
    ///
    /// A fork keeps this mark for its own copy, or a later fork would read the
    /// steered row as an older daemon's queued prompt and drop it (ADR-047).
    pub steers: Vec<String>,
}

impl JournaledTurn {
    /// Whether the journal recorded the turn's end.
    pub fn completed(&self) -> bool {
        self.status.is_some()
    }

    /// Whether a fork may copy this turn.
    ///
    /// Copied history was already finished when it was written. A live turn
    /// needs evidence of its own both ways: the journal saw it start and saw it
    /// end (interrupted counts). A prompt whose turn never started — a queued
    /// message, or one an interruption lost — is not a turn with a transcript
    /// to show.
    pub fn forkable(&self) -> bool {
        self.copied || (self.started_at.is_some() && self.status.is_some())
    }

    /// Appends one record and its journal sequence together.
    fn push_item(&mut self, seq: u64, item: JournaledItem) {
        self.item_seqs.push(seq);
        self.items.push(item);
    }

    /// Inserts one record and its journal sequence together.
    fn insert_item(&mut self, position: usize, seq: u64, item: JournaledItem) {
        self.item_seqs.insert(position, seq);
        self.items.insert(position, item);
    }

    /// Removes the record at `position` and its sequence.
    fn remove_item(&mut self, position: usize) {
        self.item_seqs.remove(position);
        self.items.remove(position);
    }

    /// Every item with its journal sequence, oldest first by that sequence.
    ///
    /// The turn's own records keep their relative order even when a later
    /// queued prompt was written first.
    pub fn items_with_seqs(&self) -> Vec<(u64, &JournaledItem)> {
        let mut pairs: Vec<(u64, &JournaledItem)> = self
            .item_seqs
            .iter()
            .copied()
            .zip(self.items.iter())
            .collect();
        pairs.sort_by_key(|(seq, _)| *seq);
        pairs
    }

    /// The turn's messages, oldest first.
    pub fn messages(&self) -> Vec<(&rein_protocol::MessageRole, &str, DateTime<Utc>)> {
        self.items
            .iter()
            .filter_map(|item| match item {
                JournaledItem::Item {
                    item: Item::Message { role, text, .. },
                    at,
                } => Some((role, text.as_str(), *at)),
                _ => None,
            })
            .collect()
    }
}

/// A scrubbed copy of one entry of a harness's own subagent's transcript
/// (ADR-157): the only form in which a transcript of a thread family that
/// has had a secret is served.
#[derive(Clone, Debug, PartialEq)]
pub struct ScrubbedTranscriptEntry {
    /// The entry's item id, which names it across reads.
    pub item_id: String,
    /// The offset of the line that last changed the entry when it was
    /// scrubbed: a raw entry changed after this has no clean copy yet.
    pub touched: u64,
    /// The entry, every value its family masked then taken out.
    pub entry: rein_protocol::NativeTranscriptEntry,
}

/// What a journal knows about the secrets a thread family has had
/// (ADR-157).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct SecretFamilyRecord {
    /// A value was masked in the family at some point.
    pub marked: bool,
    /// Since when this journal has recorded that: before it, a family's
    /// secrets are not known. `None`: never, so nothing is known.
    pub tracked_since: Option<DateTime<Utc>>,
}

/// One source conversation already imported, keyed by its identity.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ImportedSourceRecord {
    /// Source key: harness plus session id, or the transcript path.
    pub key: String,
    /// Thread the conversation became.
    pub thread_id: ThreadId,
    /// Transcript path.
    pub path: String,
    /// When it was imported.
    pub imported_at: DateTime<Utc>,
}

/// A prompt a paused thread still has to deliver, persisted with the thread.
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ParkedPrompt {
    /// The turn the prompt belongs to, already recorded in the journal.
    pub turn_id: rein_protocol::TurnId,
    /// Prompt text exactly as the person sent it, without any handoff block.
    pub text: String,
    /// The journaled id of the user message this prompt was recorded as.
    ///
    /// A parked prompt is also still in the transcript; keeping its item id
    /// lets the next handoff leave the prompt out of its own history.
    #[serde(default)]
    pub item_id: Option<String>,
    /// Attachments to deliver with it.
    pub attachments: Vec<ParkedAttachment>,
    /// The permission ceiling the sender attached to this prompt, if any.
    ///
    /// It survives a restart with the prompt: a supervised agent's message must
    /// not come back at a more permissive mode just because the daemon paused.
    #[serde(default)]
    pub mode_ceiling: Option<rein_protocol::RuntimeMode>,
    /// The outside grant that asked for this prompt, when one did.
    ///
    /// It survives a restart with the prompt: the resumed turn must re-check
    /// that the exact token family is still live, and refuse to run if the grant
    /// was revoked while the daemon was down.
    #[serde(default)]
    pub grant: Option<rein_protocol::WorkGrant>,
}

/// One attachment of a [`ParkedPrompt`].
#[derive(Clone, Debug, PartialEq, serde::Serialize, serde::Deserialize)]
pub struct ParkedAttachment {
    /// Content-addressed blob id.
    pub id: rein_protocol::AttachmentId,
    /// Absolute path of the blob on the daemon host.
    pub path: String,
    /// Media type, when known.
    pub media_type: String,
}

/// One ordered, projected event as stored.
#[derive(Clone, Debug, PartialEq)]
pub struct WireEvent {
    /// Daemon-global monotonic sequence.
    pub seq: u64,
    /// Owning thread.
    pub thread_id: ThreadId,
    /// The event sent to clients.
    pub event: Event,
}

/// One completed message, as thread search reads it (ADR-110).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct JournaledMessage {
    /// Daemon-global sequence of the `item_completed` event.
    pub seq: u64,
    /// Owning thread.
    pub thread_id: ThreadId,
    /// The turn it belongs to, which a rewind may have removed since
    /// ([`Journal::removed_turns`]).
    pub turn_id: TurnId,
    /// Message within that turn, when recorded.
    pub item_id: Option<String>,
    /// Who wrote it.
    pub role: rein_protocol::MessageRole,
    /// The message text.
    pub text: String,
}

/// The size of a stretch of the global journal.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct GlobalGap {
    /// Projected events in the stretch.
    pub events: u64,
    /// Their stored text, in bytes.
    pub bytes: u64,
    /// The count stopped at [`FollowedThreads::max_scanned`] rows before it
    /// reached the end of the stretch, so the stretch is longer than any
    /// replay (ADR-114).
    pub cut_short: bool,
}

/// Finds where a tail-first read starts (ADR-229), fed one thread's rows
/// newest first. See [`Journal::tail_cut`].
///
/// A candidate cut sits just after a `turn_completed` row where no turn was
/// running: every completion read so far has had its start read too. It is
/// kept only once the stretch down to the next such point holds no row of a
/// turn above it. A prompt queued while another turn ran was journaled inside
/// that run, so it always falls in the stretch it is checked against.
///
/// Only turns a rewind left standing count towards the tail's size, so a
/// rewound tail still holds that many turns a reader sees. A limit or error
/// notice names no turn and joins the one before it, so a completion with
/// only such notices after it is never a cut.
#[derive(Debug)]
struct TailScan {
    /// Turns the tail must hold at least.
    turns: usize,
    /// Turns whose start was read and that no rewind removed.
    started: HashSet<String>,
    /// Turns whose completion was read but not yet their start.
    running: HashSet<String>,
    /// Turns with a row above the candidate (or above the scan, without one).
    tail: HashSet<String>,
    /// Turns with a row between the candidate and the scan.
    below: HashSet<String>,
    /// The lowest message a rewind in the tail removed, or the lowest row the
    /// caller asked the tail to hold: the cut goes below it.
    must_reach: Option<u64>,
    /// The same for rewinds between the candidate and the scan.
    below_must_reach: Option<u64>,
    /// The stretches rewinds removed, as `[message, rewind)` sequences.
    removed: Vec<(u64, u64)>,
    /// A notice was read and no turn start since: the completion before it
    /// is the turn it belongs to.
    notice: bool,
    /// The cut being checked.
    candidate: Option<u64>,
}

impl TailScan {
    /// A scan for at least `turns` turns whose cut lies below `floor`, when
    /// one is given.
    fn new(turns: usize, floor: Option<u64>) -> Self {
        Self {
            turns: turns.max(1),
            started: HashSet::new(),
            running: HashSet::new(),
            tail: HashSet::new(),
            below: HashSet::new(),
            must_reach: floor,
            below_must_reach: None,
            removed: Vec::new(),
            notice: false,
            candidate: None,
        }
    }

    /// Reads one row. `rewound` is the sequence of the message a
    /// `thread_rewound` row removed. Returns the cut once it is certain.
    fn row(
        &mut self,
        seq: u64,
        kind: &str,
        turn: Option<&str>,
        rewound: Option<u64>,
    ) -> Option<u64> {
        if kind == "turn_completed" && self.running.is_empty() {
            // The point just after this row is quiet.
            if let Some(cut) = self.candidate {
                return Some(cut);
            }
            if !self.notice
                && self.started.len() >= self.turns
                && self.must_reach.is_none_or(|m| seq < m)
            {
                self.candidate = Some(seq);
                self.below.clear();
                self.below_must_reach = None;
            }
        }
        if turn.is_none() && matches!(kind, "usage_limit_hit" | "system_notice" | "error") {
            self.notice = true;
        }
        if let Some(turn) = turn {
            if self.candidate.is_some() && self.tail.contains(turn) {
                // A turn in the tail has a row below the cut: give it up, and
                // everything read since belongs to the tail.
                self.candidate = None;
                self.tail.extend(self.below.drain());
                self.must_reach = min_some(self.must_reach, self.below_must_reach.take());
            }
            if self.candidate.is_some() {
                self.below.insert(turn.to_owned());
            } else {
                self.tail.insert(turn.to_owned());
            }
            match kind {
                "turn_started" => {
                    self.running.remove(turn);
                    self.notice = false;
                    let rewound = self
                        .removed
                        .iter()
                        .any(|(from, to)| *from <= seq && seq < *to);
                    if !rewound {
                        self.started.insert(turn.to_owned());
                    }
                }
                "turn_completed" => {
                    self.running.insert(turn.to_owned());
                }
                _ => {}
            }
        }
        if let Some(rewound) = rewound {
            if rewound < seq {
                self.removed.push((rewound, seq));
            }
            if self.candidate.is_some() {
                self.below_must_reach = min_some(self.below_must_reach, Some(rewound));
            } else {
                self.must_reach = min_some(self.must_reach, Some(rewound));
            }
        }
        None
    }

    /// The cut once every row was read: the candidate, if one held.
    fn finish(self) -> Option<u64> {
        self.candidate
    }
}

fn min_some(left: Option<u64>, right: Option<u64>) -> Option<u64> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

/// Rows a [`Journal::tail_cut`] scan reads per statement.
const TAIL_SCAN_BATCH: i64 = 512;

/// What one [`Journal::compact_deltas`] pass did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct DeltaCompaction {
    /// Completed messages walked.
    pub walked: u64,
    /// Streamed delta rows removed.
    pub removed: u64,
    /// The batch stopped at its limit or its row budget: more may be left.
    pub more: bool,
}

/// What one [`Journal::compact_tool_calls`] batch did.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct ToolCallCompaction {
    /// Superseded rows removed.
    pub removed: u64,
    /// The batch ended before the horizon: call again.
    pub more: bool,
}

/// The most streamed delta rows one [`Journal::compact_deltas`] batch
/// removes. Each batch is one write transaction on the journal's only
/// writer, so it is kept short enough (well under 100 ms) that a streaming
/// reply's appends barely wait behind it.
pub const DELTA_COMPACTION_ROWS: u64 = 10_000;

/// The `type` tags of the events a connection may leave out for threads it
/// does not follow (ADR-114): a thread's transcript detail.
pub const TRANSCRIPT_DETAIL_TYPES: [&str; 4] =
    ["message_delta", "tool_call", "item_completed", "plan"];

/// The thread whose transcript detail `event` is, for the event kinds a
/// connection may leave out ([`TRANSCRIPT_DETAIL_TYPES`]); `None` for every
/// event that always goes to every connection.
pub fn transcript_detail_of(event: &Event) -> Option<&ThreadId> {
    match event {
        Event::MessageDelta { thread_id, .. }
        | Event::ItemCompleted { thread_id, .. }
        | Event::ToolCall { thread_id, .. }
        | Event::Plan { thread_id, .. } => Some(thread_id),
        _ => None,
    }
}

/// The part of the global journal one connection receives (ADR-114): every
/// row except the transcript detail of threads outside `threads`.
#[derive(Clone, Copy, Debug)]
pub struct FollowedThreads<'a> {
    /// Threads whose transcript detail the connection receives.
    pub threads: &'a HashSet<ThreadId>,
    /// The most journal rows a gap count reads, followed or not. Rows that
    /// are left out still cost a read, so the count stops here and calls the
    /// stretch [`GlobalGap::cut_short`] instead of walking hours of another
    /// thread's tokens.
    pub max_scanned: u64,
}

impl FollowedThreads<'_> {
    /// Whether the connection receives `event`.
    pub fn receives(&self, event: &Event) -> bool {
        transcript_detail_of(event).is_none_or(|thread_id| self.threads.contains(thread_id))
    }
}

/// The SQL condition matching rows a [`FollowedThreads`] receives. Its one
/// parameter is the followed thread ids as a JSON array.
fn followed_rows_sql() -> String {
    let types = TRANSCRIPT_DETAIL_TYPES
        .iter()
        .map(|kind| format!("'{kind}'"))
        .collect::<Vec<_>>()
        .join(", ");
    format!(
        // Older rows can lack a header and even valid JSON. Use the
        // row owner here, then check the decoded event before delivery.
        "(CASE WHEN h.seq IS NOT NULL THEN h.kind
               WHEN json_valid(event_json) THEN json_extract(event_json, '$.type')
          END NOT IN ({types})
          OR thread_id IN (SELECT value FROM json_each(?)))"
    )
}

/// The followed thread ids as the JSON array [`followed_rows_sql`] reads.
fn followed_json(followed: &FollowedThreads<'_>) -> String {
    serde_json::to_string(
        &followed
            .threads
            .iter()
            .map(ThreadId::as_str)
            .collect::<Vec<_>>(),
    )
    .unwrap_or_else(|_| "[]".to_owned())
}

/// At most one bounded page of a thread's projected events.
#[derive(Clone, Debug, PartialEq)]
pub struct WirePage {
    /// The page, in sequence order.
    pub events: Vec<WireEvent>,
    /// Whether a later event exists beyond the page.
    pub more: bool,
}

/// A page of a thread's events with its `thread_upserted` events left out.
#[derive(Clone, Debug, PartialEq)]
pub struct TranscriptPage {
    /// The page's other events, in sequence order.
    pub events: Vec<WireEvent>,
    /// Whether a later event exists beyond the page.
    pub more: bool,
    /// The last sequence the page covered, counting the events left out, so
    /// the next ask starts after them. `None` when the page covered nothing.
    pub through: Option<u64>,
}

/// The app a journaled `ToolCall` event for `tool_call_id` carries.
fn mcp_app_of(event: Event, tool_call_id: &str) -> Option<rein_protocol::McpAppRef> {
    match event {
        Event::ToolCall { tool_call, .. } if tool_call.tool_call_id == tool_call_id => {
            tool_call.mcp_app.map(|app| *app)
        }
        _ => None,
    }
}

/// Whether a projected event is a whole thread summary.
pub fn is_summary_event(event: &Event) -> bool {
    matches!(event, Event::ThreadUpserted(_))
}

/// One row the page walk yielded.
///
/// The walk visits the page plus the first row that did not fit. That last row
/// is only the `more` flag: its stored event text is not selected, so the page
/// never fetches the body of an event it is going to drop.
struct PageRow {
    /// Stored sequence number.
    seq: u64,
    /// The stored event text, absent on the lookahead row.
    event_json: Option<String>,
    /// Whether this row is past the page.
    stopped: bool,
    /// Whether this row is a summary the page walked past without keeping.
    skipped: bool,
}

// A write a test can land between the page statement and its answer.
//
// The page and its `more` flag come from one statement, so in production there
// is no window between them. The hook exists to prove that: with the old
// two-statement probe, an append placed here turns an empty page into
// `more=true` at an unchanged cursor.
#[cfg(test)]
pub(crate) mod page_hook {
    use std::sync::Mutex;
    use std::sync::atomic::{AtomicU64, Ordering};

    use rein_protocol::{Event, ThreadId};

    use super::SqliteJournal;

    /// The writer and the event it will append.
    pub(crate) struct Between {
        /// The journal instance whose next page read fires the hook.
        pub(crate) reader: u64,
        /// A separate connection, standing in for another writer.
        pub(crate) journal: SqliteJournal,
        /// Thread the event belongs to.
        pub(crate) thread_id: ThreadId,
        /// Event to append.
        pub(crate) events: Vec<Event>,
    }

    static BETWEEN: Mutex<Option<Between>> = Mutex::new(None);
    static NEXT_INSTANCE: AtomicU64 = AtomicU64::new(1);

    /// A new journal instance's identity, allocated when it opens.
    pub(crate) fn next_instance() -> u64 {
        NEXT_INSTANCE.fetch_add(1, Ordering::Relaxed)
    }

    /// Arms the next matching page read to append just before it answers.
    pub(crate) fn set(between: Between) {
        *BETWEEN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(between);
    }

    /// Takes the armed write when it belongs to this exact read.
    ///
    /// A page read from another journal instance or another thread leaves the
    /// arm in place: a test running in parallel cannot consume it, so its own
    /// snapshot test always finds the append it armed.
    pub(crate) fn take(reader: u64, thread_id: &ThreadId) -> Option<Between> {
        let mut armed = BETWEEN
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner());
        match armed.as_ref() {
            Some(between) if between.reader == reader && between.thread_id == *thread_id => {
                armed.take()
            }
            _ => None,
        }
    }
}

/// Journal failures.
#[derive(Debug, thiserror::Error)]
pub enum JournalError {
    /// The core event store failed.
    #[error(transparent)]
    Store(#[from] StoreError),
    /// A daemon-owned SQLite query failed.
    #[error("journal database error: {0}")]
    Database(#[from] sqlx::Error),
    /// The data directory could not be prepared.
    #[error(transparent)]
    Io(#[from] std::io::Error),
    /// A projected event could not be serialised.
    #[error("journal serialisation error: {0}")]
    Serialisation(#[from] serde_json::Error),
    /// A one-time upgrade cannot be applied without losing or merging data.
    #[error("journal upgrade refused: {0}")]
    Migration(String),
}

/// The row key alone cannot establish whose message is in the payload.
pub(crate) fn belongs_to(event: &Event, id: &ThreadId) -> bool {
    match event {
        Event::ThreadUpserted(summary) => &summary.thread_id == id,
        Event::HarnessSwitched { thread_id, .. }
        | Event::ThreadMoved { thread_id, .. }
        | Event::TurnStarted { thread_id, .. }
        | Event::MessageDelta { thread_id, .. }
        | Event::ItemCompleted { thread_id, .. }
        | Event::ToolCall { thread_id, .. }
        | Event::Plan { thread_id, .. }
        | Event::ApprovalRequested { thread_id, .. }
        | Event::ApprovalResolved { thread_id, .. }
        | Event::GuestRequested { thread_id, .. }
        | Event::GuestRequestResolved { thread_id, .. }
        | Event::TurnCompleted { thread_id, .. }
        | Event::ThreadRewound { thread_id, .. }
        | Event::RewindFellBack { thread_id, .. }
        | Event::AgentStateChanged { thread_id, .. }
        | Event::UsageLimitHit { thread_id, .. }
        | Event::SystemNotice { thread_id, .. }
        | Event::Error {
            thread_id: Some(thread_id),
            ..
        }
        | Event::MemoryChanged {
            thread_id: Some(thread_id),
            ..
        }
        | Event::SubagentSpawned {
            parent_thread_id: thread_id,
            ..
        }
        | Event::SubagentUpdated {
            parent_thread_id: thread_id,
            ..
        }
        | Event::SubagentFinished {
            parent_thread_id: thread_id,
            ..
        }
        | Event::NativeSubagentUpdated { thread_id, .. }
        | Event::CompactionRecorded { thread_id, .. }
        | Event::CompactionUpdated { thread_id, .. }
        | Event::SecretRequested { thread_id, .. }
        | Event::SecretRequestResolved { thread_id, .. } => thread_id == id,
        _ => true,
    }
}

pub(crate) fn owned_event(json: &str, id: &ThreadId) -> Result<Event, JournalError> {
    let event = serde_json::from_str(json)?;
    if !belongs_to(&event, id) {
        return Err(JournalError::Serialisation(serde::de::Error::custom(
            "saved event belongs to another thread",
        )));
    }
    Ok(event)
}

/// Old Codex questions had neither a privacy bit nor structured questions.
/// Keep the resolution but omit typed answers, even for older clients.
/// The matching card can be outside this page and ids can be reused.
pub(crate) async fn protect_answer(
    reader: &SqlitePool,
    seq: u64,
    event: &mut Event,
) -> Result<(), JournalError> {
    let Event::ApprovalResolved {
        thread_id,
        approval_id,
        option_id,
        public_answer,
        ..
    } = event
    else {
        return Ok(());
    };
    let Some(answer) = option_id.as_ref() else {
        return Ok(());
    };
    if *public_answer == Some(true) {
        return Ok(());
    }
    if public_answer.is_none() {
        let card = sqlx::query(
            "SELECT event_json FROM daemon_wire_events
             WHERE thread_id = ? AND seq < ?
               AND CASE WHEN json_valid(event_json) THEN
                 json_extract(event_json, '$.type') IN ('approval_requested','approval_resolved')
                 AND json_extract(event_json, '$.approval_id') = ?
               ELSE 1 END
             ORDER BY seq DESC LIMIT 1",
        )
        .bind(thread_id.as_str())
        .bind(seq as i64)
        .bind(approval_id.as_str())
        .fetch_optional(reader)
        .await?;
        // A damaged row says nothing about the answer, so the answer stays
        // hidden. Whether something was allowed is no typed answer.
        if let Some(Event::ApprovalRequested {
            kind,
            questions,
            options,
            ..
        }) = card
            .and_then(|row| row.try_get::<String, _>("event_json").ok())
            .and_then(|json| owned_event(&json, thread_id).ok())
            && (kind != rein_protocol::ApprovalKind::Question
                || !questions.is_empty()
                || options.iter().any(|option| &option.id == answer))
        {
            return Ok(());
        }
    }
    *option_id = None;
    *public_answer = Some(false);
    Ok(())
}

impl SqliteJournal {
    async fn protect_answers(&self, events: &mut [WireEvent]) -> Result<(), JournalError> {
        for row in events {
            protect_answer(&self.reader, row.seq, &mut row.event).await?;
        }
        Ok(())
    }
}

// Unlike a local history fold, global replay may skip a bad row. Never
// send its contents under either identity. Keep query failures visible.
fn replay_events(rows: Vec<sqlx::sqlite::SqliteRow>) -> Result<Vec<WireEvent>, JournalError> {
    let mut events = Vec::with_capacity(rows.len());
    for row in rows {
        let seq = row.try_get::<i64, _>("seq")? as u64;
        let decode = || -> Result<WireEvent, JournalError> {
            let thread_id = ThreadId::new(row.try_get::<String, _>("thread_id")?);
            let event = owned_event(row.try_get("event_json")?, &thread_id)?;
            Ok(WireEvent {
                seq,
                thread_id,
                event,
            })
        };
        match decode() {
            Ok(event) => events.push(event),
            Err(error) if error.is_damaged_row() => {
                tracing::warn!(seq, "skipping a damaged journal event during replay");
            }
            Err(error) => return Err(error),
        }
    }
    Ok(events)
}

/// The ids of the compaction records `events` (oldest first) last show
/// running: each record's latest version decides.
pub(crate) fn running_compactions<'a>(events: impl IntoIterator<Item = &'a Event>) -> Vec<String> {
    let mut order: Vec<String> = Vec::new();
    let mut latest: HashMap<String, rein_protocol::CompactionStatus> = HashMap::new();
    for event in events {
        if let Event::CompactionRecorded { record, .. } | Event::CompactionUpdated { record, .. } =
            event
            && latest.insert(record.id.clone(), record.status).is_none()
        {
            order.push(record.id.clone());
        }
    }
    order
        .into_iter()
        .filter(|id| latest.get(id) == Some(&rein_protocol::CompactionStatus::Running))
        .collect()
}

/// The live prompt named by an edit and the distinct turns it would cut.
#[derive(Debug, PartialEq, Eq)]
pub struct RewindCut {
    pub(crate) target: crate::rewind::LivePrompt,
    pub(crate) removed: Vec<TurnId>,
}

/// Which turns need their complete transcript for a journal read.
#[derive(Clone, Copy)]
pub enum TurnRead<'a> {
    /// Every turn and item.
    All,
    /// A fork needs every item through this turn, including late updates.
    Through(&'a TurnId),
    /// Turn order, user prompts and evidence of completion, for tip checks and Continue.
    Outline,
}

/// Durable log of domain and projected events.
#[async_trait]
pub trait Journal: Send + Sync {
    /// Inserts or updates metadata for one thread.
    async fn upsert_thread(&self, meta: &ThreadMeta) -> Result<(), JournalError>;

    /// Puts what was written so far on the disk itself, for a step elsewhere
    /// that must not outlive it. Best effort: a long read can put it off.
    async fn sync(&self) -> Result<(), JournalError> {
        Ok(())
    }

    /// Convert one batch of older events. True while there are more.
    async fn backfill_event_headers(&self) -> Result<bool, JournalError> {
        Ok(false)
    }

    /// Build the receipt expiry index on an older populated file during upkeep.
    async fn ensure_receipt_index(&self) -> Result<(), JournalError> {
        Ok(())
    }

    /// Read-only connection pool, shared with the writer in memory.
    fn sql_reader(&self) -> Option<&SqlitePool> {
        self.sql_pool()
    }

    /// All thread metadata, oldest first.
    async fn list_threads(&self) -> Result<Vec<ThreadMeta>, JournalError>;

    /// As for list_threads, retaining the identities of unreadable rows (ADR-302).
    async fn restore_threads(
        &self,
        _damaged: &mut Vec<QuarantinedThread>,
    ) -> Result<Vec<ThreadMeta>, JournalError> {
        self.list_threads().await
    }

    /// The boundary for exactly this turn. Never borrow a later turn's id.
    async fn provider_turn(
        &self,
        _thread_id: &ThreadId,
        _turn_id: &TurnId,
    ) -> Result<Option<ProviderTurnRecord>, JournalError> {
        Ok(None)
    }

    /// Provider transcripts already owned by rein, including retired sessions
    /// when the journal keeps their history.
    async fn owned_sessions(&self) -> Result<Vec<(HarnessKind, String)>, JournalError> {
        Ok(self
            .list_threads()
            .await?
            .into_iter()
            .filter_map(|meta| Some((meta.harness, meta.resume_id?)))
            .collect())
    }

    /// Recheck the exact native identity found while parsing one transcript.
    async fn owns_session(
        &self,
        source: rein_protocol::ImportSource,
        id: &str,
    ) -> Result<bool, JournalError> {
        Ok(self
            .owned_sessions()
            .await?
            .iter()
            .any(|(harness, owned)| *harness == source.harness() && owned == id))
    }

    /// Appends domain events plus their projected wire events in one call.
    ///
    /// The metadata upsert happens before the append so resume ids and usage
    /// survive a crash alongside the event that changed them.
    async fn append(
        &self,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
    ) -> Result<Vec<u64>, JournalError>;

    /// Appends a sent prompt's events and its undelivered marker in one commit.
    ///
    /// A Send is one fact: the message the person wrote is in the log *and* a
    /// provider has not taken it yet. Committing the two separately lets a
    /// failed write keep the message row while the marker is gone (a later
    /// handoff silently drops the request) or keep the marker while the event
    /// is gone (an undelivered item nothing can deliver). Either way the thread
    /// is left describing work that does not exist.
    async fn append_sent(
        &self,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
        item_id: &str,
    ) -> Result<Vec<u64>, JournalError>;

    /// Appends projected events that are derived (for example a tab change
    /// produced by the background ticker) without a lifecycle event.
    async fn append_wire(
        &self,
        thread_id: &ThreadId,
        wire: &[Event],
    ) -> Result<Vec<u64>, JournalError>;

    /// Projected events for one thread with `seq > after`, in order.
    async fn read_wire_since(
        &self,
        thread_id: &ThreadId,
        after: u64,
    ) -> Result<Vec<WireEvent>, JournalError>;

    /// At most one page of a thread's projected events with `seq > after`.
    ///
    /// The database stops after `max_events` rows or as soon as the page's
    /// stored text would pass `max_bytes`, so a long replay never loads the
    /// whole thread to hand back its first page. The page and its `more` flag
    /// come from one statement, so they are one snapshot. The first event is
    /// always included even when it alone is larger than the budget: an
    /// oversized event is carried whole in its own page rather than dropped or
    /// cut.
    async fn read_wire_page(
        &self,
        thread_id: &ThreadId,
        after: u64,
        max_events: usize,
        max_bytes: usize,
    ) -> Result<WirePage, JournalError>;

    /// One page of a thread's events after `after` without its whole-summary
    /// (`thread_upserted`) events.
    ///
    /// The summaries left out count for nothing against `max_events` and
    /// `max_bytes`, so a page carries as much transcript as an ordinary page
    /// would. The default reads an ordinary page and drops them; the SQLite
    /// journal leaves them out inside its one page statement.
    async fn read_transcript_page(
        &self,
        thread_id: &ThreadId,
        after: u64,
        max_events: usize,
        max_bytes: usize,
    ) -> Result<TranscriptPage, JournalError> {
        let page = self
            .read_wire_page(thread_id, after, max_events, max_bytes)
            .await?;
        let through = page.events.last().map(|event| event.seq);
        Ok(TranscriptPage {
            events: page
                .events
                .into_iter()
                .filter(|event| !is_summary_event(&event.event))
                .collect(),
            more: page.more,
            through,
        })
    }

    /// The MCP App the journaled tool call `tool_call_id` of `thread_id`
    /// rendered (ADR-149), from its latest event that carries one.
    ///
    /// App requests name only the thread and the call; the daemon takes the
    /// app's server and resource from here, never from the client. The
    /// default scans the thread; the SQLite journal narrows the rows first.
    async fn find_mcp_app(
        &self,
        thread_id: &ThreadId,
        tool_call_id: &str,
    ) -> Result<Option<rein_protocol::McpAppRef>, JournalError> {
        let events = self.read_wire_since(thread_id, 0).await?;
        Ok(events
            .into_iter()
            .rev()
            .find_map(|event| mcp_app_of(event.event, tool_call_id)))
    }

    /// Every record of the harness's own subagents `thread_id` journaled
    /// (ADR-155), oldest first.
    ///
    /// A restart reads this for every thread, to stop the ones still marked
    /// working, so the SQLite journal answers it from a partial index rather
    /// than by reading each thread's whole log.
    async fn read_native_subagent_updates(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<WireEvent>, JournalError> {
        let events = self.read_wire_since(thread_id, 0).await?;
        Ok(events
            .into_iter()
            .filter(|wire| matches!(wire.event, Event::NativeSubagentUpdated { .. }))
            .collect())
    }

    /// Every thread that journaled a harness compaction whose latest record
    /// still says running (ADR-245): a record is open only in the daemon that
    /// saw it start, so a restart closes each of them, an idle thread's
    /// included. The SQLite journal answers from one indexed read of the
    /// compaction records, never by reading each thread's log.
    async fn threads_with_running_compaction(&self) -> Result<HashSet<ThreadId>, JournalError> {
        let mut out = HashSet::new();
        for meta in self.list_threads().await? {
            let events = self.read_wire_since(&meta.thread_id, 0).await?;
            if !running_compactions(events.iter().map(|wire| &wire.event)).is_empty() {
                out.insert(meta.thread_id);
            }
        }
        Ok(out)
    }

    /// Projected events across every thread with `seq > after`, in order.
    ///
    /// This is the global replay a reconnecting subscriber asks for; the
    /// caller holds the append lock so the result is a gap-free prefix.
    async fn read_wire_since_global(&self, after: u64) -> Result<Vec<WireEvent>, JournalError>;

    /// The highest sequence number the journal has allocated, or 0 when empty.
    ///
    /// Read while the append lock is held, this is the boundary between the
    /// subscribe replay and live events.
    async fn head(&self) -> Result<u64, JournalError>;

    /// Reserve a reader before taking the append lane. Poll the returned
    /// future only under the lane so the query sees all preceding commits.
    async fn reserve_head(
        &self,
    ) -> Result<futures::future::BoxFuture<'_, Result<u64, JournalError>>, JournalError> {
        Ok(self.head())
    }

    /// How many projected events lie in `(after, through]`, and their stored
    /// size in bytes, counting at most `max_events + 1` of them.
    ///
    /// A subscribe asks this before replaying, to answer "snapshot required"
    /// instead of streaming a gap longer than the replay cap (ADR-094). The
    /// count stops one past the cap, so a gap of millions costs no more than
    /// one just over it; the byte total covers only the rows counted.
    ///
    /// With `followed`, only the rows that connection receives are counted,
    /// and the walk stops after [`FollowedThreads::max_scanned`] rows of any
    /// kind ([`GlobalGap::cut_short`]).
    async fn global_gap(
        &self,
        after: u64,
        through: u64,
        max_events: u64,
        followed: Option<FollowedThreads<'_>>,
    ) -> Result<GlobalGap, JournalError> {
        let events = self.read_wire_since_global(after).await?;
        let mut gap = GlobalGap::default();
        let limit = usize::try_from(max_events.saturating_add(1)).unwrap_or(usize::MAX);
        let mut scanned = 0_u64;
        for event in events.iter().filter(|event| event.seq <= through) {
            if gap.events as usize >= limit {
                break;
            }
            if let Some(followed) = &followed {
                if scanned >= followed.max_scanned {
                    gap.cut_short = true;
                    break;
                }
                scanned += 1;
                if !followed.receives(&event.event) {
                    continue;
                }
            }
            gap.events += 1;
            gap.bytes += serde_json::to_string(&event.event)
                .map(|text| text.len() as u64)
                .unwrap_or(0);
        }
        Ok(gap)
    }

    /// At most `limit` projected events across every thread with
    /// `after < seq <= through`, in order.
    ///
    /// The subscribe replay walks the gap in these pages after it released the
    /// append lock: rows at or below a head read under that lock never change
    /// order, so the pages need no lock to be a gap-free prefix.
    ///
    /// With `followed`, rows that connection does not receive are left out
    /// and do not count toward `limit`.
    async fn read_wire_global_page(
        &self,
        after: u64,
        through: u64,
        limit: usize,
        followed: Option<FollowedThreads<'_>>,
    ) -> Result<Vec<WireEvent>, JournalError> {
        Ok(self
            .read_wire_since_global(after)
            .await?
            .into_iter()
            .filter(|event| event.seq <= through)
            .filter(|event| followed.is_none_or(|followed| followed.receives(&event.event)))
            .take(limit)
            .collect())
    }

    /// Close the previous run at the head actually present at startup.
    async fn begin_boot(&self, _id: &str) -> Result<(), JournalError> {
        Ok(())
    }

    /// The last cursor a previous run can still vouch for in this file.
    async fn boot_end(&self, _id: &str) -> Result<Option<u64>, JournalError> {
        Ok(None)
    }

    /// A random id fixed when this journal was created (ADR-094).
    ///
    /// Sequence numbers only mean something within one journal; a client
    /// that saved threads keys them by this id so a wiped or replaced
    /// journal never resumes from a stale cursor. A journal without
    /// persistent storage (a test double) has none.
    async fn journal_id(&self) -> Result<Option<String>, JournalError> {
        Ok(None)
    }

    /// Whether one thread's journal already holds `request_id`'s answer.
    ///
    /// Send, Dismiss and every sweep retry ask this before appending, so a
    /// whole-thread read would make each answer cost the whole conversation.
    /// The SQL journal filters on the request id inside the stored event; a
    /// journal without SQL falls back to the full read.
    async fn guest_resolution_exists(
        &self,
        thread_id: &ThreadId,
        request_id: &str,
    ) -> Result<bool, JournalError> {
        Ok(self
            .read_wire_since(thread_id, 0)
            .await?
            .into_iter()
            .any(|entry| {
                matches!(
                    entry.event,
                    Event::GuestRequestResolved { request_id: id, .. } if id == request_id
                )
            }))
    }

    /// Appends a send's accepting events and its receipt in one commit
    /// (ADR-093).
    ///
    /// `pending_item` and `steer_item` mark the append as
    /// [`Self::append_sent`] and [`Self::append_steer`] do. The receipt's
    /// `seq` is ignored: it becomes the last sequence this append writes, the
    /// one the send answers with. A journal without SQL writes the receipt
    /// after the append.
    async fn append_receipted(
        &self,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
        pending_item: Option<&str>,
        steer_item: Option<&str>,
        receipt: &SendReceipt,
    ) -> Result<Vec<u64>, JournalError> {
        let seqs = match (pending_item, steer_item) {
            (Some(item_id), _) => self.append_sent(meta, domain, wire, item_id).await?,
            (None, Some(item_id)) => self.append_steer(meta, domain, wire, item_id).await?,
            (None, None) => self.append(meta, domain, wire).await?,
        };
        let mut receipt = receipt.clone();
        receipt.seq = seqs.last().copied().unwrap_or(0);
        self.record_send_receipt(&meta.thread_id, &receipt).await?;
        Ok(seqs)
    }

    /// Records a send's receipt on its own, for a send whose answer has no
    /// append of its own (a steer whose row could not be written). The first
    /// receipt for an id wins.
    async fn record_send_receipt(
        &self,
        _thread_id: &ThreadId,
        _receipt: &SendReceipt,
    ) -> Result<(), JournalError> {
        Ok(())
    }

    /// The receipt kept for a send under `client_message_id`, if it is
    /// still within [`SEND_RECEIPT_TTL`] of `now`.
    async fn send_receipt(
        &self,
        _thread_id: &ThreadId,
        _client_message_id: &str,
        _now: DateTime<Utc>,
    ) -> Result<Option<SendReceipt>, JournalError> {
        Ok(None)
    }

    /// The sequence and turn of the transcript message journaled as
    /// `item_id`, if the thread has one.
    ///
    /// A resent client message id (ADR-093) asks this before appending, so
    /// the SQL journal looks the id up through an index instead of reading the
    /// whole thread; a journal without SQL falls back to the full read.
    async fn message_item(
        &self,
        thread_id: &ThreadId,
        item_id: &str,
    ) -> Result<Option<(u64, TurnId)>, JournalError> {
        Ok(self
            .read_wire_since(thread_id, 0)
            .await?
            .into_iter()
            .find_map(|entry| match entry.event {
                Event::ItemCompleted {
                    turn_id,
                    item: Item::Message { item_id: id, .. },
                    ..
                } if id == item_id => Some((entry.seq, turn_id)),
                _ => None,
            }))
    }

    /// When the newest completed item that carries its own source time was
    /// written, for a thread that never ran (an import, a fork or a move).
    ///
    /// Every start asks this for each such thread, so the SQL journal reads
    /// the thread's rows newest first and stops at the first match instead of
    /// decoding the whole conversation; a journal without SQL falls back to
    /// the full read.
    async fn latest_item_completed_at(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Option<DateTime<Utc>>, JournalError> {
        Ok(self
            .read_wire_since(thread_id, 0)
            .await?
            .into_iter()
            .rev()
            .find_map(|entry| match entry.event {
                Event::ItemCompleted { at: Some(at), .. } => Some(at),
                _ => None,
            }))
    }

    /// Whether the thread's journal holds the guest card for `request_id`.
    ///
    /// The SQL journal filters inside the stored events; a journal without
    /// SQL falls back to the full read.
    async fn guest_card_exists(
        &self,
        thread_id: &ThreadId,
        request_id: &str,
    ) -> Result<bool, JournalError> {
        Ok(self
            .read_wire_since(thread_id, 0)
            .await?
            .into_iter()
            .any(|entry| {
                matches!(
                    entry.event,
                    Event::GuestRequested { request, .. } if request.request_id == request_id
                )
            }))
    }

    /// The domain log for one thread, used to rebuild lifecycle state.
    async fn read_domain(&self, thread_id: &ThreadId) -> Result<Vec<ThreadEvent>, JournalError>;

    /// The lifecycle state of a thread created at `created_at`, as its whole
    /// domain log folds to (ADR-263).
    ///
    /// The SQL journal starts from the thread's stored state when that fits
    /// the log and reads only the events after it. A stored state that is
    /// missing, damaged, stale or folded by other rules is not used: the
    /// whole log is replayed instead, which is always kept.
    async fn read_lifecycle(
        &self,
        thread_id: &ThreadId,
        created_at: DateTime<Utc>,
    ) -> Result<ThreadState, JournalError> {
        Ok(apply_all(
            ThreadState::new(created_at),
            &self.read_domain(thread_id).await?,
        ))
    }

    /// Threads whose stored lifecycle state is missing or far behind their
    /// log (ADR-263), each for [`Self::store_lifecycle_state`].
    async fn lifecycle_states_due(&self) -> Result<Vec<ThreadId>, JournalError> {
        Ok(Vec::new())
    }

    /// Folds a thread's log and stores the state it ends in, for the next
    /// start. The log itself keeps every event.
    async fn store_lifecycle_state(&self, _thread_id: &ThreadId) -> Result<(), JournalError> {
        Ok(())
    }

    /// The thread's events of the given `type` tags, oldest first. A journal
    /// without SQL returns every event, so a caller still matches on them.
    async fn read_wire_of_types(
        &self,
        thread_id: &ThreadId,
        _types: &[&str],
    ) -> Result<Vec<WireEvent>, JournalError> {
        self.read_wire_since(thread_id, 0).await
    }

    /// The newest turn the thread's journal saw start, and the sequence of
    /// that `turn_started` row.
    async fn newest_turn_started(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Option<(u64, TurnId)>, JournalError> {
        Ok(self
            .read_wire_since(thread_id, 0)
            .await?
            .into_iter()
            .rev()
            .find_map(|wire| match wire.event {
                Event::TurnStarted { turn_id, .. } => Some((wire.seq, turn_id)),
                _ => None,
            }))
    }

    /// The turns this thread's rewinds removed from the conversation.
    async fn removed_turns(&self, thread_id: &ThreadId) -> Result<HashSet<TurnId>, JournalError> {
        let events = self.read_wire_since(thread_id, 0).await?;
        Ok(upkeep::rewound_turns(events.iter().map(|wire| &wire.event)))
    }

    /// Builds the index [`Self::removed_turns`] looks a thread's rewinds up
    /// in, once per database and in the background.
    async fn ensure_rewind_index(&self) -> Result<(), JournalError> {
        Ok(())
    }

    /// Whether the one-time migration `name` already ran on this journal.
    ///
    /// A journal with no migration table (a test double) has nothing to
    /// migrate, so the default answers yes.
    async fn migration_applied(&self, _name: &str) -> Result<bool, JournalError> {
        Ok(true)
    }

    /// Records that the one-time migration `name` finished.
    async fn mark_migration_applied(&self, _name: &str) -> Result<(), JournalError> {
        Ok(())
    }

    /// When the one-time migration `name` was first attempted.
    ///
    /// The first call stores `now`; every later call returns that stored
    /// time, so a migration that has to run again judges the journal as of
    /// its first attempt. A journal with no migration table answers `now`.
    async fn migration_started(
        &self,
        _name: &str,
        now: DateTime<Utc>,
    ) -> Result<DateTime<Utc>, JournalError> {
        Ok(now)
    }

    /// The visible turns of one thread, in the order they were journaled.
    ///
    /// Forking reads this to copy exactly the transcript through a turn,
    /// keeping each message's own time.
    async fn read_journaled_turns(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<JournaledTurn>, JournalError>;

    /// For a fork or tip check. Only the requested prefix has complete
    /// items. Every turn keeps its place and forkability.
    async fn read_turns_for(
        &self,
        thread_id: &ThreadId,
        _read: TurnRead<'_>,
    ) -> Result<Vec<JournaledTurn>, JournalError> {
        self.read_journaled_turns(thread_id).await
    }

    /// Locate an editable prompt and the turns after it. Non-SQL journals
    /// use the complete replay as the reference fold.
    async fn rewind_cut(
        &self,
        thread_id: &ThreadId,
        item: &str,
    ) -> Result<Option<RewindCut>, JournalError> {
        let events = self.read_wire_since(thread_id, 0).await?;
        let prompts = crate::rewind::live_prompts(&events);
        Ok(prompts
            .iter()
            .position(|prompt| prompt.item_id == item)
            .map(|index| RewindCut {
                target: prompts[index].clone(),
                removed: crate::rewind::removed_turns(&prompts, index),
            }))
    }

    /// Whether an edit removed the prompt for a missing fork target.
    async fn prompt_was_removed(
        &self,
        thread_id: &ThreadId,
        turn: &TurnId,
    ) -> Result<bool, JournalError> {
        let events = self.read_wire_since(thread_id, 0).await?;
        Ok(crate::rewind::removed_turn_ids(&events).contains(turn))
    }

    /// Records the provider's own id for one turn.
    ///
    /// A native fork that can copy through a named turn names this id, so the
    /// mapping has to outlive the daemon run that saw it. Writing the same turn
    /// twice keeps the first id: a provider that renames its turn is not a case
    /// any adapter reports, and the first id is the one the source really ran.
    async fn note_native_turn(
        &self,
        thread_id: &ThreadId,
        turn_id: &rein_protocol::TurnId,
        native_turn_id: &str,
    ) -> Result<(), JournalError>;

    /// Appends a steer's transcript row and marks it as part of its turn.
    ///
    /// A steer is written into the turn that was running, next to its own
    /// prompt. The mark is what lets a replay tell it from a prompt an older
    /// journal filed under the running turn, which belongs to the next turn
    /// that starts instead (ADR-047).
    async fn append_steer(
        &self,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
        steer_item: &str,
    ) -> Result<Vec<u64>, JournalError>;

    /// Appends a fork's copied transcript with the steers it keeps.
    ///
    /// A copy reproduces the source's rows, including the steers written into
    /// a running turn. Those rows need their own marks under the fork's thread
    /// id in the same append, or a replay of the fork cannot tell them from a
    /// queued prompt and silently drops them from a later fork.
    async fn append_fork(
        &self,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
        steer_items: &[&str],
    ) -> Result<Vec<u64>, JournalError>;

    /// Clears the handoff flag only when the row is still on `switch_generation`.
    ///
    /// A session that accepted a handoff may report it after the thread has
    /// switched again. This changes that one flag and nothing else, and only
    /// while the switch the session belongs to is still the durable one, so a
    /// late write can never restore an old harness, model or resume id.
    async fn clear_handoff_pending(
        &self,
        thread_id: &ThreadId,
        switch_generation: u64,
    ) -> Result<bool, JournalError>;

    /// Records that a dead imported resume fell back to a handoff.
    ///
    /// Only the fallback's own fields change (the resume id is cleared, the
    /// handoff flag is set and the import's native resume is spent), and only
    /// while the row still belongs to the switch the fallback saw. A fallback
    /// that finishes after the thread moved again therefore cannot restore the
    /// old harness's metadata or spend the new one's one native resume.
    async fn fall_back_from_native_resume(
        &self,
        thread_id: &ThreadId,
        switch_generation: u64,
        rewind_fallback: bool,
    ) -> Result<bool, JournalError>;

    /// Forgets a pending item once a provider accepted its prompt.
    async fn mark_item_accepted(
        &self,
        thread_id: &ThreadId,
        item_id: &str,
    ) -> Result<(), JournalError>;

    /// Every journaled user item no provider has accepted, oldest row first.
    async fn pending_item_ids(&self, thread_id: &ThreadId) -> Result<Vec<String>, JournalError>;

    /// Inserts or refreshes one thread → pull request link.
    async fn upsert_pr_link(&self, link: &PrLinkRecord) -> Result<(), JournalError>;

    /// Removes one thread → pull request link.
    async fn remove_pr_link(
        &self,
        thread_id: &ThreadId,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(), JournalError>;

    /// Records (or, with `None`, clears) the outcome a linked PR ended with.
    ///
    /// Only a merged or closed PR is stored; an open one clears the row's
    /// outcome so a reopen is never mistaken for an end. A link that no
    /// longer exists is left alone.
    async fn set_pr_link_outcome(
        &self,
        thread_id: &ThreadId,
        repo: &ForgeRepoRef,
        number: u32,
        outcome: Option<&PrLinkOutcome>,
    ) -> Result<(), JournalError> {
        let _ = (thread_id, repo, number, outcome);
        Ok(())
    }

    /// Every PR link one thread holds, oldest link first.
    async fn pr_links_for_thread(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<PrLinkRecord>, JournalError>;

    /// Every thread that links one PR, oldest link first.
    async fn pr_links_for_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<Vec<PrLinkRecord>, JournalError>;

    /// Every PR link, for thread search (ADR-110).
    ///
    /// A journal without links (a test double) has none.
    async fn all_pr_links(&self) -> Result<Vec<PrLinkRecord>, JournalError> {
        Ok(Vec::new())
    }

    /// Completed messages older than `before` (every message when `None`),
    /// newest first, at most `limit` of them: one page of thread search
    /// (ADR-110). The SQL journal walks a partial index; a journal without SQL
    /// reads the whole log.
    ///
    /// Messages of turns a rewind removed are included: the caller leaves them
    /// out with [`Self::removed_turns`].
    async fn messages_before(
        &self,
        before: Option<u64>,
        limit: u32,
        scope: Option<&HashSet<ThreadId>>,
    ) -> Result<Vec<JournaledMessage>, JournalError> {
        let mut messages: Vec<JournaledMessage> = self
            .read_wire_since_global(0)
            .await?
            .into_iter()
            .filter(|entry| before.is_none_or(|before| entry.seq < before))
            .filter(|entry| scope.is_none_or(|ids| ids.contains(&entry.thread_id)))
            .filter(|entry| belongs_to(&entry.event, &entry.thread_id))
            .filter_map(|entry| match entry.event {
                Event::ItemCompleted {
                    turn_id,
                    item:
                        Item::Message {
                            item_id,
                            role,
                            text,
                            ..
                        },
                    ..
                } => Some(JournaledMessage {
                    item_id: Some(item_id),
                    seq: entry.seq,
                    thread_id: entry.thread_id,
                    turn_id,
                    role,
                    text,
                }),
                _ => None,
            })
            .collect();
        messages.sort_by_key(|message| std::cmp::Reverse(message.seq));
        messages.truncate(limit as usize);
        Ok(messages)
    }

    /// Replaces every persisted PR watch with `watches`.
    ///
    /// One snapshot, written in one transaction, so a watcher that ended by
    /// any path cannot be left behind and restored after a restart. The grant
    /// travels with the watcher.
    async fn replace_pr_watches(&self, watches: &[StoredPrWatch]) -> Result<(), JournalError> {
        self.save_pr_watches(watches, None).await
    }

    /// An explicit stop also covers the matching unreadable row, which is
    /// absent from a normal snapshot. A missing PR means the whole thread.
    async fn save_pr_watches(
        &self,
        watches: &[StoredPrWatch],
        removed: Option<(&ThreadId, Option<(&ForgeRepoRef, u32)>)>,
    ) -> Result<(), JournalError> {
        let _ = (watches, removed);
        Ok(())
    }

    /// Every persisted PR watch, oldest first.
    async fn pr_watches(&self) -> Result<Vec<StoredPrWatch>, JournalError> {
        Ok(Vec::new())
    }

    /// Skip these threads during journal compaction (ADR-302).
    fn set_compaction_holds(&self, _ids: HashSet<ThreadId>) {}

    /// Removes thread summaries a later summary of the same thread replaced,
    /// among the events at or below `through` (ADR-124). At most `limit` are
    /// removed per call; returns how many were.
    ///
    /// A summary is a projection, not history: a client that replays past one
    /// always reaches the newer summary that replaced it, which is never
    /// removed. Transcripts never read summaries. The caller keeps recent
    /// events whole, so a client that was briefly away replays exactly what
    /// it missed.
    async fn compact_summaries(&self, _through: u64, _limit: usize) -> Result<u64, JournalError> {
        Ok(0)
    }

    /// Build the index under the maintenance gate, then release the gate
    /// before the first batch of discovery reads.
    async fn prepare_delta_compaction(&self) -> Result<(), JournalError> {
        Ok(())
    }

    /// Folds the streamed text of finished replies (ADR-229).
    ///
    /// Walks up to `limit` completed messages at or below `through` that no
    /// earlier pass walked, stopping early once a reply takes the batch past
    /// [`DELTA_COMPACTION_ROWS`] removed rows; `more` says whether to call
    /// again. For each one whose final text is journaled, every
    /// `message_delta` row of that reply except its first is removed: the
    /// completed item already carries the whole text, and every reader (the
    /// clients' fold, the transcript rebuild, handoff and search) replaces
    /// the streamed text with it. The first delta stays so the reply keeps
    /// its place and time among the turn's tool calls. A reply whose final
    /// text is empty keeps its deltas, since handoff then reads them.
    async fn compact_deltas(
        &self,
        _through: u64,
        _limit: usize,
    ) -> Result<DeltaCompaction, JournalError> {
        Ok(DeltaCompaction::default())
    }

    /// Removes the rows a finished tool call replaced (ADR-263), over the
    /// next stretch of the journal at or below `through` that no earlier
    /// batch walked; `more` says whether to call again.
    ///
    /// Every update of a call is journaled whole, so a call that ran leaves
    /// several copies of its input. For each finished row, the call's rows of
    /// the same turn that still say running go, except its first, which keeps
    /// the card's place and time in the turn. Every reader takes the newest
    /// row of a call, or its finished one. A row that holds something the
    /// finished one lacks (an edit's diffstat, an MCP App, the input) stays,
    /// and so does everything of a call that never finished.
    async fn compact_tool_calls(&self, _through: u64) -> Result<ToolCallCompaction, JournalError> {
        Ok(ToolCallCompaction::default())
    }

    /// The journal's file and how much of it holds nothing (ADR-263); `None`
    /// for a journal without a file.
    async fn space(&self) -> Result<Option<(std::path::PathBuf, StoreSpace)>, JournalError> {
        Ok(None)
    }

    /// Rebuilds the journal's file without its free space (ADR-263). Every
    /// write waits until it is done, so only a person's request does this;
    /// the caller has checked the disk and that nothing runs.
    async fn reclaim_space(&self) -> Result<(), JournalError> {
        Ok(())
    }

    /// Gives a bounded amount of free space back to the disk, when the file
    /// can do that a little at a time; answers whether more is left.
    async fn release_free_space(&self) -> Result<bool, JournalError> {
        Ok(false)
    }

    /// Where a tail-first read of `thread_id` starts (ADR-229): the sequence
    /// after which the newest `turns` turns of the events in
    /// `(after, before)` lie, or `None` when that is the whole range.
    ///
    /// The cut sits just after a turn's completion where no turn was running
    /// and no turn after it has a row before it, so each turn's rows, its
    /// queued prompt included, land on one side. A rewind after the cut
    /// always finds the message it removed after the cut too, and only turns
    /// a rewind left standing count towards `turns`. A limit or error notice
    /// stays with the turn before it. With `floor`, the cut also lies below
    /// that sequence (a card still waiting must be in the tail). A journal
    /// that cannot tell reads the whole range.
    async fn tail_cut(
        &self,
        _thread_id: &ThreadId,
        _after: u64,
        _before: Option<u64>,
        _turns: usize,
        _floor: Option<u64>,
    ) -> Result<Option<u64>, JournalError> {
        Ok(None)
    }

    /// A thread's events in `(after, before)`, as one page within
    /// `limits` (most events, most bytes) or whole, with or without its
    /// summaries (ADR-229).
    async fn read_window(
        &self,
        thread_id: &ThreadId,
        after: u64,
        before: Option<u64>,
        limits: Option<(usize, usize)>,
        skip_summaries: bool,
    ) -> Result<TranscriptPage, JournalError> {
        let below = |event: &WireEvent| before.is_none_or(|before| event.seq < before);
        let (events, through, more) = match limits {
            Some((max_events, max_bytes)) => {
                let page = self
                    .read_wire_page(thread_id, after, max_events, max_bytes)
                    .await?;
                let whole = page.events.iter().all(below);
                let events: Vec<WireEvent> = page.events.into_iter().filter(below).collect();
                let through = events.last().map(|event| event.seq);
                (events, through, page.more && whole)
            }
            None => {
                let events: Vec<WireEvent> = self
                    .read_wire_since(thread_id, after)
                    .await?
                    .into_iter()
                    .filter(below)
                    .collect();
                let through = events.last().map(|event| event.seq);
                (events, through, false)
            }
        };
        Ok(TranscriptPage {
            events: events
                .into_iter()
                .filter(|event| !skip_summaries || !is_summary_event(&event.event))
                .collect(),
            more,
            through,
        })
    }

    /// The guest messages of `thread_id` below `below` still waiting for the
    /// owner (ADR-229), `waiting` naming every one the thread's state holds.
    /// A tail-first read sends them with its newest turns, since the card
    /// above the composer must not wait for older pages.
    async fn unresolved_guest_requests(
        &self,
        _thread_id: &ThreadId,
        _below: u64,
        _waiting: &[String],
    ) -> Result<Vec<WireEvent>, JournalError> {
        Ok(Vec::new())
    }

    /// The lowest sequence at which `thread_id` asked one of the approvals
    /// or questions in `approvals` (by the id clients show) or one of the
    /// secret cards in `secrets` (by request id), ADR-229. A tail-first read
    /// reaches down to it, so a card still waiting (a subagent's, which can
    /// outlive the turn it was shown in) is answered from the turn it is in.
    async fn first_open_wait(
        &self,
        _thread_id: &ThreadId,
        _approvals: &[String],
        _secrets: &[String],
    ) -> Result<Option<u64>, JournalError> {
        Ok(None)
    }

    /// Read-only SQLite access for indexed recovery queries, when available.
    fn recovery_reader(&self) -> Option<&SqlitePool> {
        None
    }

    /// The SQLite pool backing this journal, when it has one.
    ///
    /// Guest links live in the same database file as the thread journal
    /// (ADR-044), so the daemon needs the pool rather than a second writer.
    fn sql_pool(&self) -> Option<&SqlitePool> {
        None
    }

    /// Inserts or refreshes one thread → issue link.
    async fn upsert_issue_link(&self, link: &IssueLinkRecord) -> Result<(), JournalError>;

    /// Removes one thread → issue link.
    async fn remove_issue_link(
        &self,
        thread_id: &ThreadId,
        scope: &rein_protocol::IssueScope,
        issue_id: &str,
    ) -> Result<(), JournalError>;

    /// Every issue link one thread holds, oldest link first.
    async fn issue_links_for_thread(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<IssueLinkRecord>, JournalError>;

    /// Every scheduled task, oldest first, with its most recent run.
    async fn list_schedules(&self) -> Result<Vec<ScheduleTask>, JournalError>;

    /// One scheduled task, when it exists.
    async fn schedule(
        &self,
        task_id: &ScheduleTaskId,
    ) -> Result<Option<ScheduleTask>, JournalError>;

    /// Inserts or replaces one scheduled task.
    async fn upsert_schedule(&self, task: &ScheduleTask) -> Result<(), JournalError>;

    /// Deletes one task and its run history, returning whether the task existed.
    async fn delete_schedule(&self, task_id: &ScheduleTaskId) -> Result<bool, JournalError>;

    /// Appends one run, fills in its durable id, and trims the task's history
    /// to the newest `keep` entries.
    async fn append_schedule_run(
        &self,
        run: &mut ScheduleRun,
        keep: usize,
    ) -> Result<(), JournalError>;

    /// Appends one run and replaces the task's scheduling state in one
    /// transaction.
    ///
    /// A run and the advancement it describes land together or not at all, so
    /// a crash cannot leave a slot either double-run or lost.
    async fn commit_schedule_run(
        &self,
        run: &mut ScheduleRun,
        task: &ScheduleTask,
        keep: usize,
        launch: Option<&str>,
    ) -> Result<(), JournalError>;

    /// A task's runs, newest first, at most `limit`.
    async fn schedule_runs(
        &self,
        task_id: &ScheduleTaskId,
        limit: usize,
    ) -> Result<Vec<ScheduleRun>, JournalError>;

    /// Every source conversation already imported, oldest first.
    async fn list_imported_sources(&self) -> Result<Vec<ImportedSourceRecord>, JournalError>;

    /// Remembers that a source conversation became `thread_id`.
    async fn record_imported_source(
        &self,
        record: &ImportedSourceRecord,
    ) -> Result<(), JournalError>;

    /// Claims a source conversation and writes its thread in one transaction.
    ///
    /// Returns the new thread's wire sequence numbers, or `None` when another
    /// run already claimed the source or a thread owns its native session.
    /// A crash between the claim and the thread write rolls both back, so
    /// a retry imports the conversation once.
    async fn commit_thread_import(
        &self,
        claim: &ImportedSourceRecord,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
    ) -> Result<Option<Vec<u64>>, JournalError>;

    /// Remembers that `family` (a thread family's root) had a value masked
    /// (ADR-157). A journal without that record keeps nothing, and then
    /// answers that it cannot tell.
    async fn mark_secret_family(&self, family: &ThreadId) -> Result<(), JournalError> {
        let _ = family;
        Ok(())
    }

    /// Whether `family` had a value masked, as far as this journal knows.
    async fn secret_family(&self, family: &ThreadId) -> Result<SecretFamilyRecord, JournalError> {
        let _ = family;
        Ok(SecretFamilyRecord {
            marked: true,
            tracked_since: None,
        })
    }

    /// The scrubbed copies kept of one harness subagent's transcript
    /// (ADR-157). A journal that keeps none answers none, so nothing of a
    /// family with secrets is served from it.
    async fn scrubbed_transcript(
        &self,
        thread_id: &ThreadId,
        task_id: &str,
    ) -> Result<Vec<ScrubbedTranscriptEntry>, JournalError> {
        let _ = (thread_id, task_id);
        Ok(Vec::new())
    }

    /// Keeps scrubbed copies of entries of one harness subagent's
    /// transcript, replacing older copies of the same entries.
    async fn keep_scrubbed_transcript(
        &self,
        thread_id: &ThreadId,
        task_id: &str,
        entries: &[ScrubbedTranscriptEntry],
    ) -> Result<(), JournalError> {
        let _ = (thread_id, task_id, entries);
        Ok(())
    }
}

/// What a journal has written since it opened (ADR-124).
///
/// The write-path budget in docs/performance.md is checked against these: a
/// streamed reply must cost a bounded number of commits, not one per token.
#[derive(Debug, Default)]
pub struct WriteCounts {
    commits: AtomicU64,
    thread_rows: AtomicU64,
    wire_events: AtomicU64,
    pruned_wire_events: AtomicU64,
}

/// A copy of [`WriteCounts`] at one moment.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct WriteCountsSnapshot {
    /// Transactions that wrote thread events (appends of any kind).
    pub commits: u64,
    /// Thread rows written, in full.
    pub thread_rows: u64,
    /// Wire events inserted.
    pub wire_events: u64,
    /// Superseded wire events removed by compaction.
    pub pruned_wire_events: u64,
}

impl WriteCounts {
    fn snapshot(&self) -> WriteCountsSnapshot {
        WriteCountsSnapshot {
            commits: self.commits.load(Ordering::Relaxed),
            thread_rows: self.thread_rows.load(Ordering::Relaxed),
            wire_events: self.wire_events.load(Ordering::Relaxed),
            pruned_wire_events: self.pruned_wire_events.load(Ordering::Relaxed),
        }
    }

    fn add(counter: &AtomicU64, by: u64) {
        counter.fetch_add(by, Ordering::Relaxed);
    }
}

/// SQLite-backed journal.
#[derive(Clone, Debug)]
pub struct SqliteJournal {
    store: SqliteEventStore,
    /// The one writer connection. Every write, and every read that must see
    /// the writer's own uncommitted work, goes here.
    pool: SqlitePool,
    /// Read-only connections for replays, pages and searches (ADR-124), so a
    /// reconnecting client's catch-up never queues behind a commit. The same
    /// pool as `pool` for an in-memory journal.
    reader: SqlitePool,
    /// A fingerprint of each thread row as this
    /// journal last committed it (ADR-124), shared by every clone of this
    /// journal.
    ///
    /// An append whose metadata is unchanged writes no row, and a changed one
    /// writes only the provider turns that changed. The lock is taken before
    /// the writer connection and held through the commit, so the cache always
    /// matches what is on disk; any doubt (a failed write, a direct `UPDATE`)
    /// drops the thread's entry, and the next write is a full one.
    written: std::sync::Arc<tokio::sync::Mutex<WrittenRows>>,
    /// How much this journal wrote, for the write-path budget (ADR-124).
    counts: std::sync::Arc<WriteCounts>,
    compaction_holds: std::sync::Arc<std::sync::RwLock<std::sync::Arc<HashSet<ThreadId>>>>,
    /// Whether this journal has made sure the summary index exists.
    summary_index: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Whether this journal has made sure the streamed-delta index exists.
    delta_index: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// The same for the tool-call and the rewind index (ADR-263).
    tool_call_index: std::sync::Arc<std::sync::atomic::AtomicBool>,
    rewind_index: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// A pause the next append takes after its commit (tests).
    #[cfg(test)]
    after_commit: std::sync::Arc<std::sync::Mutex<Option<std::sync::Arc<CommitPause>>>>,
    /// Identifies this journal in tests, so a page hook fires only for its own
    /// read.
    #[cfg(test)]
    instance: u64,
    /// Full ownership scans during an import, for the batch-size test.
    #[cfg(test)]
    pub(crate) ownership_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Reads of a thread's whole log (`read_wire_since(_, 0)`), for tests
    /// that prove a path no longer needs one.
    #[cfg(test)]
    whole_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Lifecycle rows read to fold a thread's state, for the same purpose.
    #[cfg(test)]
    lifecycle_rows_read: std::sync::Arc<std::sync::atomic::AtomicUsize>,
}

/// The id the journal at `path` was created with (ADR-094), read without
/// opening it as a daemon would: read-only, never created or migrated, so
/// `reind journal-id` can ask while a daemon of another version runs on it.
/// `None` when there is no journal there yet, or it predates the id.
pub async fn read_journal_id(path: &std::path::Path) -> Result<Option<String>, JournalError> {
    if !path.exists() {
        return Ok(None);
    }
    let options = sqlx::sqlite::SqliteConnectOptions::new()
        .filename(path)
        .read_only(true)
        .create_if_missing(false);
    let pool = sqlx::sqlite::SqlitePoolOptions::new()
        .max_connections(1)
        .connect_with(options)
        .await?;
    let id = sqlx::query_scalar::<_, String>(
        "SELECT value FROM daemon_journal_meta WHERE key = 'journal_id'",
    )
    .fetch_optional(&pool)
    .await;
    pool.close().await;
    match id {
        Ok(id) => Ok(id),
        // A journal from before ADR-094 has no such table.
        Err(sqlx::Error::Database(error)) if error.message().contains("no such table") => Ok(None),
        Err(error) => Err(error.into()),
    }
}

impl SqliteJournal {
    /// Opens (or creates) a database file and applies both schemas.
    pub async fn connect(path: impl AsRef<std::path::Path>) -> Result<Self, JournalError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            crate::config::create_private_dir(parent)
                .map_err(|error| JournalError::Io(std::io::Error::other(error.to_string())))?;
        }
        let store = SqliteEventStore::connect(path).await?;
        Self::from_store(store).await
    }

    /// Opens an in-memory journal for tests.
    pub async fn in_memory() -> Result<Self, JournalError> {
        let store = SqliteEventStore::in_memory().await?;
        Self::from_store(store).await
    }

    /// Opens (or creates) a journal file.
    pub async fn open(path: impl AsRef<std::path::Path>) -> Result<Self, JournalError> {
        let store = SqliteEventStore::connect(path).await?;
        Self::from_store(store).await
    }

    async fn from_store(store: SqliteEventStore) -> Result<Self, JournalError> {
        let pool = store.pool().clone();
        let reader = store.reader().clone();
        let journal = Self {
            store,
            pool,
            reader,
            written: Default::default(),
            counts: Default::default(),
            compaction_holds: Default::default(),
            summary_index: Default::default(),
            delta_index: Default::default(),
            tool_call_index: Default::default(),
            rewind_index: Default::default(),
            #[cfg(test)]
            after_commit: Default::default(),
            #[cfg(test)]
            instance: page_hook::next_instance(),
            #[cfg(test)]
            ownership_reads: Default::default(),
            #[cfg(test)]
            whole_reads: Default::default(),
            #[cfg(test)]
            lifecycle_rows_read: Default::default(),
        };
        journal.ensure_schema().await?;
        Ok(journal)
    }

    async fn ensure_schema(&self) -> Result<(), JournalError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_threads (
                thread_id      TEXT PRIMARY KEY,
                host           TEXT NOT NULL,
                harness        TEXT NOT NULL,
                title          TEXT NOT NULL,
                title_source   TEXT NOT NULL DEFAULT 'prompt',
                workspace_path TEXT NOT NULL,
                model          TEXT NOT NULL,
                created_at     TEXT NOT NULL,
                usage_json     TEXT NOT NULL,
                resume_id      TEXT,
                runtime_mode   TEXT NOT NULL DEFAULT 'approval_required',
                reasoning_effort TEXT,
                fast           INTEGER NOT NULL DEFAULT 0,
                model_fast_json TEXT NOT NULL DEFAULT '{}',
                advertised_models_json TEXT NOT NULL DEFAULT '[]',
                worktree_json  TEXT,
                parent_thread_id TEXT,
                subagent_id    TEXT,
                agent_id       TEXT,
                agent_fingerprint TEXT,
                parked_json    TEXT,
                imported_json  TEXT,
                rewind_json    TEXT,
                worktree_identity_json TEXT,
                provider_turns_json TEXT,
                forked_json    TEXT,
                handoff_pending INTEGER NOT NULL DEFAULT 0,
                switch_generation INTEGER NOT NULL DEFAULT 0,
                chat           INTEGER NOT NULL DEFAULT 0,
                start_id       TEXT,
                context_json   TEXT,
                reported_model TEXT,
                effort_named   INTEGER,
                restart_json   TEXT,
                queued_json    TEXT NOT NULL DEFAULT '[]',
                claimed_json   TEXT NOT NULL DEFAULT '[]',
                previous_harnesses_json TEXT NOT NULL DEFAULT '[]',
                side_chat_of   TEXT,
                moves_json TEXT,
                group_json     TEXT,
                goal_json      TEXT,
                goal_controls_json TEXT,
                instructions_json TEXT,
                checkout_json  TEXT,
                on_pull_request INTEGER NOT NULL DEFAULT 0
            )",
        )
        .execute(&self.pool)
        .await?;

        // `CREATE TABLE IF NOT EXISTS` cannot add columns to a database written
        // by an older daemon, so every column added since the first release is
        // checked and added here, all in one locked upgrade.
        self.ensure_columns(
            "daemon_threads",
            &[
                ("runtime_mode", "TEXT NOT NULL DEFAULT 'approval_required'"),
                ("worktree_json", "TEXT"),
                ("parent_thread_id", "TEXT"),
                ("subagent_id", "TEXT"),
                ("agent_id", "TEXT"),
                ("agent_fingerprint", "TEXT"),
                ("parked_json", "TEXT"),
                ("imported_json", "TEXT"),
                ("rewind_json", "TEXT"),
                ("worktree_identity_json", "TEXT"),
                ("provider_turns_json", "TEXT"),
                ("forked_json", "TEXT"),
                ("handoff_pending", "INTEGER NOT NULL DEFAULT 0"),
                ("switch_generation", "INTEGER NOT NULL DEFAULT 0"),
                ("chat", "INTEGER NOT NULL DEFAULT 0"),
                ("start_id", "TEXT"),
                ("context_json", "TEXT"),
                ("reasoning_effort", "TEXT"),
                ("fast", "INTEGER NOT NULL DEFAULT 0"),
                ("model_fast_json", "TEXT NOT NULL DEFAULT '{}'"),
                ("advertised_models_json", "TEXT NOT NULL DEFAULT '[]'"),
                ("title_source", "TEXT NOT NULL DEFAULT 'prompt'"),
                ("queued_json", "TEXT NOT NULL DEFAULT '[]'"),
                ("claimed_json", "TEXT NOT NULL DEFAULT '[]'"),
                ("reported_model", "TEXT"),
                ("effort_named", "INTEGER"),
                ("previous_harnesses_json", "TEXT NOT NULL DEFAULT '[]'"),
                ("side_chat_of", "TEXT"),
                ("restart_json", "TEXT"),
                ("moves_json", "TEXT"),
                ("group_json", "TEXT"),
                ("goal_json", "TEXT"),
                ("goal_controls_json", "TEXT"),
                ("instructions_json", "TEXT"),
                ("checkout_json", "TEXT"),
                ("on_pull_request", "INTEGER NOT NULL DEFAULT 0"),
            ],
        )
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_wire_events (
                seq         INTEGER PRIMARY KEY AUTOINCREMENT,
                thread_id   TEXT NOT NULL,
                event_json  TEXT NOT NULL,
                recorded_at TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        // One random id per journal (ADR-094). `INSERT OR IGNORE` keeps the
        // first one forever, so it changes only with the database itself,
        // which is also the only time sequence numbers start over.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_journal_meta (
                key   TEXT PRIMARY KEY,
                value TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT OR IGNORE INTO daemon_journal_meta (key, value) VALUES ('journal_id', ?)",
        )
        .bind(format!("jrn_{}", uuid::Uuid::now_v7().simple()))
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_boots (
                boot_id TEXT PRIMARY KEY,
                through_seq INTEGER,
                closed_at INTEGER
            )",
        )
        .execute(&self.pool)
        .await?;

        self.ensure_columns("daemon_boots", &[("closed_at", "INTEGER")])
            .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS daemon_boot_expiry ON daemon_boots(closed_at)")
            .execute(&self.pool)
            .await?;

        // A restored copy can be opened by an older daemon first. Its
        // inserts omit the marker and invalidate the open boot atomically,
        // before an upgrade can mistake its new head for the old boot's.
        // The constant 1 takes no payload bytes in SQLite. Existing rows
        // need neither a backfill nor a scan.
        self.ensure_columns("daemon_wire_events", &[("boot_tracked", "INTEGER")])
            .await?;
        sqlx::query("CREATE INDEX IF NOT EXISTS daemon_open_boot ON daemon_boots(through_seq) WHERE through_seq IS NULL")
            .execute(&self.pool).await?;
        // A database created before this guard existed (or recovered
        // without triggers) cannot vouch for the open run either.
        sqlx::query(
            "DELETE FROM daemon_boots WHERE through_seq IS NULL AND NOT EXISTS
             (SELECT 1 FROM sqlite_master WHERE type='trigger' AND name='daemon_untracked_writer')",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE TRIGGER IF NOT EXISTS daemon_untracked_writer AFTER INSERT ON daemon_wire_events
             WHEN NEW.boot_tracked IS NOT 1
             BEGIN DELETE FROM daemon_boots WHERE through_seq IS NULL; END",
        ).execute(&self.pool).await?;

        self.ensure_headers().await?;

        // Each thread's lifecycle log folded up to `through_seq` (ADR-263), so
        // a start does not replay every tool call ever made. Only a shortcut:
        // `mark` ties it to the fold's rules and to the event it ends at, and
        // one that does not fit is replaced by a full replay. An older daemon
        // ignores the table and appends events after it.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_lifecycle_states (
                thread_id   TEXT PRIMARY KEY,
                through_seq INTEGER NOT NULL,
                state_json  TEXT NOT NULL,
                mark        TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        // The lifecycle log's first migration declared this index beside a
        // UNIQUE constraint on the same columns, which is an index already, so
        // every append wrote two (ADR-263). Dropped here and not by a new
        // migration, which an older daemon would refuse to open (ADR-220).
        sqlx::query("DROP INDEX IF EXISTS idx_thread_events_thread_seq")
            .execute(&self.pool)
            .await?;

        // The provider's own id for an rein turn, when its adapter reported
        // one. A native fork names it as the turn to copy through, so it has to
        // outlive the daemon run that produced it.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_turn_native_ids (
                thread_id      TEXT NOT NULL,
                turn_id        TEXT NOT NULL,
                native_turn_id TEXT NOT NULL,
                PRIMARY KEY (thread_id, turn_id)
            )",
        )
        .execute(&self.pool)
        .await?;

        // Each delivered prompt's provider ids, one row per turn (ADR-124).
        // They used to be one JSON map in the thread row, rewritten whole on
        // every append; now a prompt writes its own row once. A row from an
        // older daemon keeps its map in `provider_turns_json` until the
        // thread's next write moves it here.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_provider_turns (
                thread_id   TEXT NOT NULL,
                turn_id     TEXT NOT NULL,
                record_json TEXT NOT NULL,
                PRIMARY KEY (thread_id, turn_id)
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_wire_events_thread_seq
             ON daemon_wire_events (thread_id, seq)",
        )
        .execute(&self.pool)
        .await?;

        // A guest answer is looked up by request id before every Send, Dismiss
        // and sweep retry. The partial expression index keeps that a lookup on
        // the request id instead of a walk of every event the thread holds.
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_wire_events_guest_resolution
             ON daemon_wire_events (json_extract(event_json, '$.request_id'))
             WHERE json_extract(event_json, '$.type') = 'guest_request_resolved'",
        )
        .execute(&self.pool)
        .await?;

        // A message sent under a client's id (ADR-093) is looked up by its item
        // id before it is appended, so a resend after a lost answer finds the
        // first one instead of appending it again. Only completed items carry
        // an item id this index is asked about.
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_wire_events_item
             ON daemon_wire_events (json_extract(event_json, '$.item.item_id'))
             WHERE json_extract(event_json, '$.type') = 'item_completed'",
        )
        .execute(&self.pool)
        .await?;

        // A restart stops every harness subagent a lost session left marked
        // working (ADR-156), in every thread, so their records are found
        // without reading each thread's whole log.
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_wire_events_native_subagents
             ON daemon_wire_events (thread_id, seq)
             WHERE json_extract(event_json, '$.type') = 'native_subagent_updated'",
        )
        .execute(&self.pool)
        .await?;

        // A restart closes every harness compaction a lost daemon left
        // running (ADR-245), an idle thread's too, so the compaction records
        // of every thread are read from this index, not from each log.
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_wire_events_compactions
             ON daemon_wire_events (seq)
             WHERE json_extract(event_json, '$.type')
               IN ('compaction_recorded', 'compaction_updated')",
        )
        .execute(&self.pool)
        .await?;

        // Thread search (ADR-110) walks completed messages newest first. Only
        // a small share of wire events are completed messages (most are
        // streamed deltas), so a partial index on the sequence lets a search
        // step through just those, in order, and stop early.
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_wire_events_messages
             ON daemon_wire_events (seq)
             WHERE json_extract(event_json, '$.type') = 'item_completed'
               AND json_extract(event_json, '$.item.kind') = 'message'",
        )
        .execute(&self.pool)
        .await?;

        // A person's message is journaled before a provider accepts it. The
        // queue lives in memory across turns but not across a restart, so the
        // ids of messages no provider has accepted are kept durably. A later
        // handoff leaves those items out instead of reading a prompt that was
        // waiting as if the old provider had already seen it.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_pending_items (
                thread_id TEXT NOT NULL,
                item_id   TEXT NOT NULL,
                PRIMARY KEY (thread_id, item_id)
            )",
        )
        .execute(&self.pool)
        .await?;

        // What a send under a client message id was answered (ADR-093),
        // written in the commit that accepted it and kept for a day, so a
        // resend gets the same answer after a restart or after the message
        // left the queue.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_send_receipts (
                thread_id         TEXT NOT NULL,
                client_message_id TEXT NOT NULL,
                turn_id           TEXT NOT NULL,
                seq               INTEGER NOT NULL,
                queued_message_id TEXT,
                unrecorded        INTEGER NOT NULL,
                recorded_at       TEXT NOT NULL,
                PRIMARY KEY (thread_id, client_message_id)
            )",
        )
        .execute(&self.pool)
        .await?;

        // Index an empty store now. Upkeep handles existing receipts so
        // upgrading a busy machine never sorts a day's sends at startup.
        if sqlx::query_scalar::<_, i64>("SELECT 1 FROM daemon_send_receipts LIMIT 1")
            .fetch_optional(&self.pool)
            .await?
            .is_none()
        {
            self.ensure_receipt_index().await?;
        }

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_steer_items (
                thread_id TEXT NOT NULL,
                item_id   TEXT NOT NULL,
                PRIMARY KEY (thread_id, item_id)
            )",
        )
        .execute(&self.pool)
        .await?;

        // Thread ↔ pull request links live beside the thread rows so they
        // survive a restart. A live PR state is never stored: it is read from
        // the forge whenever it is shown. Only a final outcome (merged or
        // closed) is kept, for auto-settle (ADR-056); see `PrLinkOutcome`.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_pr_links (
                thread_id  TEXT NOT NULL,
                account_id TEXT NOT NULL,
                forge      TEXT NOT NULL,
                base_url   TEXT NOT NULL,
                owner      TEXT NOT NULL,
                repo       TEXT NOT NULL,
                number     INTEGER NOT NULL,
                linked_at  TEXT NOT NULL,
                state      TEXT,
                merged_at  TEXT,
                closed_at  TEXT,
                checked_at TEXT,
                PRIMARY KEY (thread_id, forge, base_url, owner, repo, number)
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_pr_links_pr
             ON daemon_pr_links (forge, base_url, owner, repo, number)",
        )
        .execute(&self.pool)
        .await?;
        // The cached outcome a link's PR ended with (forward-only; an older
        // daemon ignores the columns). All four are NULL until a read finds
        // the PR merged or closed, and go back to NULL if it is reopened. A
        // new table already has them; a journal from before them gets all four
        // in one locked upgrade.
        self.ensure_columns(
            "daemon_pr_links",
            &[
                ("state", "TEXT"),
                ("merged_at", "TEXT"),
                ("closed_at", "TEXT"),
                ("checked_at", "TEXT"),
            ],
        )
        .await?;

        // A PR watch is work that outlives the daemon, so it and its outside
        // grant are stored here. A restart restores the watcher instead of
        // dropping it, and never without the grant it was created under.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_pr_watches (
                thread_id  TEXT NOT NULL,
                account_id TEXT NOT NULL,
                forge      TEXT NOT NULL,
                base_url   TEXT NOT NULL,
                owner      TEXT NOT NULL,
                repo       TEXT NOT NULL,
                number     INTEGER NOT NULL,
                client_id  TEXT,
                family     TEXT,
                ceiling    TEXT,
                watched_at TEXT NOT NULL,
                PRIMARY KEY (thread_id, forge, base_url, owner, repo, number)
            )",
        )
        .execute(&self.pool)
        .await?;
        // What the watcher was told, while news waits for its thread.
        self.ensure_columns(
            "daemon_pr_watches",
            &[
                ("told", "TEXT"),
                ("dispatch", "TEXT"),
                ("after_told", "TEXT"),
            ],
        )
        .await?;

        // An older daemon must never turn a queued final notice into a
        // live watch. Only the new reader looks at this table.
        sqlx::query("CREATE TABLE IF NOT EXISTS daemon_pr_finals (payload TEXT NOT NULL)")
            .execute(&self.pool)
            .await?;
        // Preserve the stop keys even if a final receipt becomes unreadable.
        self.ensure_columns(
            "daemon_pr_finals",
            &[("thread_id", "TEXT"), ("pr_key", "TEXT")],
        )
        .await?;
        for row in sqlx::query("SELECT rowid,payload FROM daemon_pr_finals WHERE thread_id IS NULL")
            .fetch_all(&self.pool)
            .await?
        {
            #[derive(serde::Deserialize)]
            struct Identity {
                thread_id: ThreadId,
                repo: ForgeRepoRef,
                number: u32,
            }
            let Ok(payload) = row.try_get::<&str, _>("payload") else {
                continue;
            };
            if let Ok(id) = serde_json::from_str::<Identity>(payload) {
                sqlx::query("UPDATE daemon_pr_finals SET thread_id=?, pr_key=? WHERE rowid=? AND payload=? AND thread_id IS NULL")
                    .bind(id.thread_id.as_str()).bind(final_key(&id.repo,id.number)?)
                    .bind(row.try_get::<i64,_>("rowid")?).bind(payload).execute(&self.pool).await?;
            }
        }
        sqlx::query("CREATE TABLE IF NOT EXISTS daemon_pr_receipts (ticket TEXT PRIMARY KEY, queued INTEGER NOT NULL)")
            .execute(&self.pool).await?;

        // Issue links keep the scope as JSON so a future tracker does not need
        // a schema change; `scope_key` is the stable identity for conflicts.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_issue_links (
                thread_id  TEXT NOT NULL,
                account_id TEXT NOT NULL,
                scope_kind TEXT NOT NULL,
                scope_key  TEXT NOT NULL,
                scope_json TEXT NOT NULL,
                issue_id   TEXT NOT NULL,
                identifier TEXT,
                title      TEXT,
                linked_at  TEXT NOT NULL,
                PRIMARY KEY (thread_id, scope_kind, scope_key, issue_id)
            )",
        )
        .execute(&self.pool)
        .await?;
        // A database written before the link stored its human identity still
        // opens: the two columns are added empty, and the UI falls back to a
        // generic label for those links.
        self.ensure_columns(
            "daemon_issue_links",
            &[("identifier", "TEXT"), ("title", "TEXT")],
        )
        .await?;

        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_issue_links_thread
             ON daemon_issue_links (thread_id)",
        )
        .execute(&self.pool)
        .await?;

        // Scheduled tasks live in the same journal file as threads so a
        // restart restores the timer, the webhook secret and the run history.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_schedules (
                task_id        TEXT PRIMARY KEY,
                name           TEXT NOT NULL,
                host           TEXT NOT NULL,
                workspace_path TEXT NOT NULL,
                harness        TEXT NOT NULL,
                agent_id       TEXT,
                model          TEXT NOT NULL,
                runtime_mode   TEXT NOT NULL,
                prompt         TEXT NOT NULL,
                schedule_json  TEXT NOT NULL,
                timezone       TEXT NOT NULL,
                destination    TEXT NOT NULL,
                enabled        INTEGER NOT NULL,
                thread_id      TEXT,
                webhook_secret TEXT,
                once_consumed  INTEGER NOT NULL DEFAULT 0,
                once_slot      TEXT,
                next_run_at    TEXT,
                created_at     TEXT NOT NULL,
                updated_at     TEXT NOT NULL,
                tuning_json    TEXT,
                webhook_filters TEXT
            )",
        )
        .execute(&self.pool)
        .await?;

        // A database written before the once-consumed marker exists needs the
        // column added; the default keeps every stored task re-runnable.
        // The spent marker now carries the slot's identity; a database from
        // before that column derives it from the stored schedule on read.
        // A task from before the effort and fast tier names neither (ADR-250);
        // an older daemon ignores the column (see `ScheduleTuning`). One from
        // before filters has none (ADR-268).
        self.ensure_columns(
            "daemon_schedules",
            &[
                ("once_consumed", "INTEGER NOT NULL DEFAULT 0"),
                ("once_slot", "TEXT"),
                ("tuning_json", "TEXT"),
                ("webhook_filters", "TEXT"),
                ("launch", "TEXT"),
                ("launch_state", "TEXT"),
                ("launch_json", "TEXT"),
                ("launch_receipt", "TEXT"),
                ("previous_thread_id", "TEXT"),
            ],
        )
        .await?;

        sqlx::query("CREATE UNIQUE INDEX IF NOT EXISTS idx_daemon_schedule_launch ON daemon_schedules(launch) WHERE launch IS NOT NULL").execute(&self.pool).await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_schedule_runs (
                run_id        INTEGER PRIMARY KEY AUTOINCREMENT,
                task_id       TEXT NOT NULL,
                scheduled_for TEXT,
                started_at    TEXT NOT NULL,
                thread_id     TEXT,
                outcome       TEXT NOT NULL,
                detail        TEXT
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_schedule_runs_task
             ON daemon_schedule_runs (task_id, run_id)",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_active_session
             ON daemon_threads (harness, resume_id) WHERE resume_id IS NOT NULL",
        )
        .execute(&self.pool)
        .await?;

        // A worktree move, rewind or harness switch can clear or replace the
        // resume id. Remember the old pair in the *same* transaction, even
        // when an older daemon writes the row. Only the two importable
        // harnesses need this history. No transcript content is stored here.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_retired_sessions (
                harness   TEXT NOT NULL,
                resume_id TEXT NOT NULL,
                PRIMARY KEY (harness, resume_id)
            )",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE TRIGGER IF NOT EXISTS daemon_retire_session
             AFTER UPDATE OF harness, resume_id ON daemon_threads
             WHEN OLD.resume_id IS NOT NULL AND OLD.harness IN ('claude_code', 'codex')
               AND (OLD.harness IS NOT NEW.harness OR OLD.resume_id IS NOT NEW.resume_id)
             BEGIN
               INSERT INTO daemon_retired_sessions (harness, resume_id)
               VALUES (OLD.harness, OLD.resume_id) ON CONFLICT DO NOTHING;
             END",
        )
        .execute(&self.pool)
        .await?;

        // One row per source conversation that became a thread, so a second
        // import run never duplicates it.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_imported_sources (
                source_key  TEXT PRIMARY KEY,
                thread_id   TEXT NOT NULL,
                path        TEXT NOT NULL,
                imported_at TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        // Thread families that had a value masked (ADR-157), and since when
        // this journal has recorded them: a harness subagent's transcript of
        // such a family is served only from the scrubbed copies below.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_secret_families (
                family    TEXT PRIMARY KEY,
                marked_at TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT OR IGNORE INTO daemon_journal_meta (key, value)
             VALUES ('secret_families_since', ?)",
        )
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        // Scrubbed copies of harness subagents' transcript entries (ADR-157),
        // one row per entry, kept against the offset of the line that last
        // changed it. No secret value is ever written here.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_scrubbed_transcripts (
                thread_id  TEXT NOT NULL,
                task_id    TEXT NOT NULL,
                item_id    TEXT NOT NULL,
                touched    INTEGER NOT NULL,
                entry_json TEXT NOT NULL,
                PRIMARY KEY (thread_id, task_id, item_id)
            )",
        )
        .execute(&self.pool)
        .await?;

        // A claim used to spell its kind only in the id that followed, so a
        // session id that looked like a path key was read as one. Store the
        // kind on rows written before that, once, in one write transaction.
        self.migrate_import_claims().await?;
        crate::import::registration::ensure(&self.pool).await?;

        Ok(())
    }

    /// Gives every claim written before kinds were stored its stored identity.
    ///
    /// The whole table is read before anything is written: each row keeps its
    /// own thread and path, and the new keys are checked to be distinct. Two
    /// rows can never collapse into one claim, and a rename cannot land on a
    /// row that has not been renamed yet.
    async fn migrate_import_claims(&self) -> Result<(), JournalError> {
        const MIGRATION: &str = "import_claim_kinds";
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_migrations (
                name       TEXT PRIMARY KEY,
                applied_at TEXT NOT NULL
            )",
        )
        .execute(&mut *tx)
        .await?;
        let applied: Option<String> =
            sqlx::query_scalar("SELECT name FROM daemon_migrations WHERE name = ?")
                .bind(MIGRATION)
                .fetch_optional(&mut *tx)
                .await?;
        if applied.is_none() {
            // The thread's stored import metadata names the conversation's own
            // session id, which is the only trustworthy way to tell a legacy
            // session claim whose id looks like a path key from a path claim.
            let rows = sqlx::query(
                "SELECT claim.source_key, claim.thread_id, claim.path, claim.imported_at,
                        thread.imported_json
                   FROM daemon_imported_sources AS claim
                   LEFT JOIN daemon_threads AS thread
                     ON thread.thread_id = claim.thread_id",
            )
            .fetch_all(&mut *tx)
            .await?;
            let mut claims: Vec<(String, String, String, String)> = Vec::with_capacity(rows.len());
            let mut seen: HashSet<String> = HashSet::with_capacity(rows.len());
            for row in rows {
                let key: String = row.try_get("source_key")?;
                let imported_json: Option<String> = row.try_get("imported_json")?;
                let migrated = migrated_claim_key(&key, imported_json.as_deref());
                if !seen.insert(migrated.clone()) {
                    return Err(JournalError::Migration(format!(
                        "two import claims would become {migrated}"
                    )));
                }
                claims.push((
                    migrated,
                    row.try_get("thread_id")?,
                    row.try_get("path")?,
                    row.try_get("imported_at")?,
                ));
            }
            // Every row is written back under its own new key. Deleting first
            // means no rename can replace a row that is still waiting.
            sqlx::query("DELETE FROM daemon_imported_sources")
                .execute(&mut *tx)
                .await?;
            for (key, thread_id, path, imported_at) in claims {
                sqlx::query(
                    "INSERT INTO daemon_imported_sources
                        (source_key, thread_id, path, imported_at)
                     VALUES (?, ?, ?, ?)",
                )
                .bind(key)
                .bind(thread_id)
                .bind(path)
                .bind(imported_at)
                .execute(&mut *tx)
                .await?;
            }
            sqlx::query("INSERT INTO daemon_migrations (name, applied_at) VALUES (?, ?)")
                .bind(MIGRATION)
                .bind(Utc::now().to_rfc3339())
                .execute(&mut *tx)
                .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Adds each of `columns` (name, definition) that `table` is missing.
    async fn ensure_columns(
        &self,
        table: &str,
        columns: &[(&str, &str)],
    ) -> Result<(), JournalError> {
        // Two daemons may open the same journal at once. The check and the
        // `ALTER TABLE`s run inside one write transaction (`BEGIN IMMEDIATE`),
        // so the second process can only look after the first committed and
        // sees the columns it added, instead of both seeing them missing and
        // racing to add them. One transaction per table, not per column, keeps
        // the number of times a starting daemon waits for the write lock (each
        // wait bounded by the connection's busy timeout) small and fixed.
        let mut conn = self.pool.acquire().await?;
        sqlx::query("BEGIN IMMEDIATE").execute(&mut *conn).await?;
        match add_columns(&mut conn, table, columns).await {
            Ok(()) => {
                sqlx::query("COMMIT").execute(&mut *conn).await?;
                Ok(())
            }
            Err(error) => {
                let _ = sqlx::query("ROLLBACK").execute(&mut *conn).await;
                Err(error)
            }
        }
    }
}

/// Test-only pause between a table's column check and its `ALTER`s.
///
/// A test that wants two daemons to contend must keep the first one inside
/// that window, otherwise the two finishes arrive one after the other and the
/// race never happens. Production builds have no gate.
#[cfg(test)]
mod migration_gate {
    use std::sync::atomic::{AtomicBool, AtomicUsize, Ordering};
    use std::time::Duration;

    static ARMED: AtomicBool = AtomicBool::new(false);
    /// How often the duplicate-column fallback ran. A properly locked upgrade
    /// never needs it, so a test can prove the lock did the work.
    static FALLBACKS: AtomicUsize = AtomicUsize::new(0);

    pub(super) fn arm() {
        ARMED.store(true, Ordering::SeqCst);
    }

    pub(super) fn disarm() {
        ARMED.store(false, Ordering::SeqCst);
    }

    pub(super) async fn pause() {
        if ARMED.load(Ordering::SeqCst) {
            tokio::time::sleep(Duration::from_millis(500)).await;
        }
    }

    pub(super) fn record_fallback() {
        FALLBACKS.fetch_add(1, Ordering::SeqCst);
    }

    pub(super) fn reset_fallbacks() {
        FALLBACKS.store(0, Ordering::SeqCst);
    }

    pub(super) fn fallbacks() -> usize {
        FALLBACKS.load(Ordering::SeqCst)
    }
}

/// Adds the missing ones of `columns`, on the caller's locked connection.
async fn add_columns(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
    columns: &[(&str, &str)],
) -> Result<(), JournalError> {
    let rows = sqlx::query(&format!("PRAGMA table_info({table})"))
        .fetch_all(&mut *conn)
        .await?;
    let existing: HashSet<String> = rows
        .iter()
        .filter_map(|row| row.try_get::<String, _>("name").ok())
        .collect();
    let missing: Vec<_> = columns
        .iter()
        .filter(|(column, _)| !existing.contains(*column))
        .collect();
    if missing.is_empty() {
        return Ok(());
    }
    #[cfg(test)]
    migration_gate::pause().await;
    for (column, definition) in missing {
        alter_add_column(conn, table, column, definition).await?;
    }
    Ok(())
}

/// Runs the `ALTER`, treating a column another writer already added as done.
async fn alter_add_column(
    conn: &mut sqlx::SqliteConnection,
    table: &str,
    column: &str,
    definition: &str,
) -> Result<(), JournalError> {
    match sqlx::query(&format!(
        "ALTER TABLE {table} ADD COLUMN {column} {definition}"
    ))
    .execute(&mut *conn)
    .await
    {
        Ok(_) => Ok(()),
        // A writer that never took the lock (an older build, or another
        // tool) may have added the column after the check. That is exactly
        // the state this migration wants, so it is already applied.
        Err(sqlx::Error::Database(error)) if error.message().contains("duplicate column name") => {
            #[cfg(test)]
            migration_gate::record_fallback();
            Ok(())
        }
        Err(error) => Err(error.into()),
    }
}

/// The key a legacy import claim should become.
///
/// When the claim's thread still records the conversation it came from, that
/// metadata names the original session id, and a non-empty id makes the claim a
/// session claim even when the id itself is spelled like a path key. Without
/// metadata the old spelling rules decide, which is all an older database can
/// offer.
fn migrated_claim_key(key: &str, imported_json: Option<&str>) -> String {
    if let Some(origin) =
        imported_json.and_then(|json| serde_json::from_str::<ImportedOrigin>(json).ok())
    {
        return match origin
            .session_id
            .as_deref()
            .map(str::trim)
            .filter(|id| !id.is_empty())
        {
            Some(id) => rein_protocol::source_key(origin.source, Some(id), &origin.source_path),
            // The thread's metadata names no session, so the claim is about a
            // file version and already carries its path, size and fingerprint.
            None => key.to_owned(),
        };
    }
    match rein_protocol::migrated_claim_key(key) {
        Some(migrated) => migrated,
        // A path claim already pins its file.
        None => key.to_owned(),
    }
}

/// Marks a journaled user item undelivered on any connection.
async fn mark_item_pending_on(
    conn: &mut sqlx::SqliteConnection,
    thread_id: &ThreadId,
    item_id: &str,
) -> Result<(), JournalError> {
    sqlx::query(
        "INSERT INTO daemon_pending_items (thread_id, item_id) VALUES (?, ?)
         ON CONFLICT(thread_id, item_id) DO NOTHING",
    )
    .bind(thread_id.as_str())
    .bind(item_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// Records one send's receipt and drops receipts past their keep window.
async fn insert_send_receipt_on(
    conn: &mut sqlx::SqliteConnection,
    thread_id: &ThreadId,
    receipt: &SendReceipt,
) -> Result<(), JournalError> {
    if let Some(rest) = receipt
        .client_message_id
        .strip_prefix(crate::pr_links::RECEIPT_PREFIX)
    {
        let expected = rest
            .split_once(':')
            .and_then(|(n, _)| n.parse::<usize>().ok())
            .unwrap_or(0);
        let ticket = &receipt.client_message_id;
        let rows = sqlx::query(
            "SELECT thread_id, account_id, forge, base_url, owner, repo, number,
                    client_id, family, ceiling, watched_at, told, after_told
             FROM daemon_pr_watches WHERE thread_id=? AND dispatch=?",
        )
        .bind(thread_id.as_str())
        .bind(ticket)
        .fetch_all(&mut *conn)
        .await?;
        if expected == 0 || rows.len() != expected {
            return Err(JournalError::Migration(
                "The pull request watch changed before delivery.".into(),
            ));
        }
        let queued = receipt.queued_message_id.is_some();
        sqlx::query("INSERT INTO daemon_pr_receipts(ticket,queued) VALUES(?,?)")
            .bind(ticket)
            .bind(queued)
            .execute(&mut *conn)
            .await?;
        // Earlier remarks may still be queued when the final notice starts at once.
        for row in rows {
            if row.try_get::<Option<String>, _>("after_told")?.is_none() {
                save_final_on(conn, pr_watch_from_row(row)?).await?;
            }
        }
        sqlx::query(
            "DELETE FROM daemon_pr_watches WHERE thread_id=? AND dispatch=? AND after_told IS NULL",
        )
        .bind(thread_id.as_str())
        .bind(ticket)
        .execute(&mut *conn)
        .await?;
        sqlx::query("UPDATE daemon_pr_watches SET told=after_told, after_told=NULL, dispatch=NULL WHERE thread_id=? AND dispatch=?")
            .bind(thread_id.as_str()).bind(ticket).execute(&mut *conn).await?;
        return Ok(());
    }
    if receipt
        .client_message_id
        .starts_with(crate::schedules::LAUNCH_PREFIX)
    {
        // Compare and claim inside the append. A concurrent edit, delete or
        // earlier acceptance rolls the entire prompt back.
        // An older daemon cannot see the receipt. Take the accepted
        // slot off its clock too, and bind the first continuing thread.
        let claimed: Vec<String> = sqlx::query_scalar(
            "UPDATE daemon_schedules SET launch_receipt=?, launch_state='accepted',
             next_run_at=CASE WHEN json_extract(launch_json,'$.trigger')='Scheduled'
                              THEN json_extract(launch_json,'$.next') ELSE next_run_at END,
             thread_id=CASE WHEN destination='new_thread' THEN thread_id ELSE COALESCE(thread_id,?) END
             WHERE launch=? AND launch_state='admitted' AND launch_receipt IS NULL
             RETURNING task_id")
            .bind(serde_json::to_string(&(thread_id,&receipt.turn_id,&receipt.queued_message_id))?)
            .bind(thread_id.as_str())
            .bind(&receipt.client_message_id).fetch_all(&mut *conn).await?;
        let [task_id] = claimed.as_slice() else {
            return Err(JournalError::Migration(
                "This scheduled launch is no longer current.".into(),
            ));
        };
        spend_accepted_retry(conn, task_id).await?;
        return Ok(());
    }
    let now = receipt.recorded_at;
    sqlx::query("DELETE FROM daemon_send_receipts WHERE recorded_at < ?")
        .bind(receipt_time(now - SEND_RECEIPT_TTL))
        .execute(&mut *conn)
        .await?;
    sqlx::query(
        "INSERT INTO daemon_send_receipts
             (thread_id, client_message_id, turn_id, seq, queued_message_id, unrecorded, recorded_at)
         VALUES (?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(thread_id, client_message_id) DO NOTHING",
    )
    .bind(thread_id.as_str())
    .bind(&receipt.client_message_id)
    .bind(receipt.turn_id.as_str())
    .bind(receipt.seq as i64)
    .bind(receipt.queued_message_id.as_ref().map(|id| id.as_str().to_owned()))
    .bind(i64::from(receipt.unrecorded))
    .bind(receipt_time(now))
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A receipt time as stored: fixed-width UTC, so the text comparison the
/// expiry uses orders the same as the times.
fn receipt_time(at: DateTime<Utc>) -> String {
    at.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

/// Marks one transcript row as a steer written into the running turn.
async fn mark_steer_item_on(
    conn: &mut sqlx::SqliteConnection,
    thread_id: &ThreadId,
    item_id: &str,
) -> Result<(), JournalError> {
    sqlx::query(
        "INSERT INTO daemon_steer_items (thread_id, item_id) VALUES (?, ?)
         ON CONFLICT(thread_id, item_id) DO NOTHING",
    )
    .bind(thread_id.as_str())
    .bind(item_id)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// A thread row's column values, serialised once: hashed to tell whether
/// the row changed, and bound when it did (ADR-124).
#[derive(Hash)]
struct ThreadRowValues {
    thread_id: String,
    host: String,
    harness: String,
    title: String,
    title_source: &'static str,
    workspace_path: String,
    model: String,
    created_at: String,
    usage_json: String,
    resume_id: Option<String>,
    runtime_mode: String,
    reasoning_effort: Option<String>,
    fast: i64,
    model_fast_json: String,
    advertised_models_json: String,
    worktree_json: String,
    parent_thread_id: Option<String>,
    subagent_id: Option<String>,
    agent_id: Option<String>,
    agent_fingerprint: Option<String>,
    parked_json: String,
    queued_json: String,
    claimed_json: String,
    imported_json: String,
    rewind_json: String,
    worktree_identity_json: String,
    forked_json: String,
    handoff_pending: i64,
    switch_generation: i64,
    chat: i64,
    start_id: Option<String>,
    context_json: Option<String>,
    reported_model: Option<String>,
    effort_named: Option<i64>,
    previous_harnesses_json: String,
    side_chat_of: Option<String>,
    restart_json: Option<String>,
    group_json: Option<String>,
    moves_json: Option<String>,
    goal_json: Option<String>,
    goal_controls_json: Option<String>,
    instructions_json: Option<String>,
    checkout_json: Option<String>,
    on_pull_request: i64,
}

impl ThreadRowValues {
    fn of(meta: &ThreadMeta) -> Result<Self, JournalError> {
        let harness = serde_json::to_string(&meta.harness)?;
        let runtime_mode = serde_json::to_string(&meta.runtime_mode)?;
        Ok(Self {
            thread_id: meta.thread_id.as_str().to_owned(),
            host: meta.host.as_str().to_owned(),
            harness: harness.trim_matches('"').to_owned(),
            title: meta.title.clone(),
            title_source: meta.title_source.as_str(),
            workspace_path: meta.workspace_path.clone(),
            model: meta.model.clone(),
            created_at: meta.created_at.to_rfc3339(),
            usage_json: serde_json::to_string(&meta.usage)?,
            resume_id: meta.resume_id.clone(),
            runtime_mode: runtime_mode.trim_matches('"').to_owned(),
            reasoning_effort: meta.reasoning_effort.clone(),
            fast: meta.fast as i64,
            model_fast_json: serde_json::to_string(&meta.model_fast)?,
            advertised_models_json: serde_json::to_string(&meta.advertised_models)?,
            worktree_json: serde_json::to_string(&meta.worktree)?,
            parent_thread_id: meta
                .parent_thread_id
                .as_ref()
                .map(|id| id.as_str().to_owned()),
            subagent_id: meta.subagent_id.as_ref().map(|id| id.as_str().to_owned()),
            agent_id: meta.agent_id.clone(),
            agent_fingerprint: meta.agent_fingerprint.clone(),
            parked_json: serde_json::to_string(&meta.parked)?,
            queued_json: serde_json::to_string(&meta.queued)?,
            claimed_json: serde_json::to_string(&meta.claimed)?,
            imported_json: serde_json::to_string(&meta.imported)?,
            rewind_json: serde_json::to_string(&meta.pending_rewind)?,
            worktree_identity_json: serde_json::to_string(&meta.worktree_identity)?,
            forked_json: serde_json::to_string(&meta.forked_from)?,
            handoff_pending: meta.handoff_pending as i64,
            switch_generation: meta.switch_generation as i64,
            chat: meta.chat as i64,
            start_id: meta.start_id.clone(),
            context_json: meta
                .context
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
            reported_model: meta.reported_model.clone(),
            effort_named: meta.effort_named.map(i64::from),
            previous_harnesses_json: serde_json::to_string(&meta.previous_harnesses)?,
            side_chat_of: meta.side_chat_of.as_ref().map(|id| id.as_str().to_owned()),
            // An untouched record stays NULL, as every row before ADR-117 is.
            restart_json: (meta.restart != RestartRecord::default())
                .then(|| serde_json::to_string(&meta.restart))
                .transpose()?,
            moves_json: (meta.moves != ThreadMoves::default())
                .then(|| serde_json::to_string(&meta.moves))
                .transpose()?,
            group_json: meta.group.as_ref().map(serde_json::to_string).transpose()?,
            goal_json: meta.goal.as_ref().map(serde_json::to_string).transpose()?,
            // None waiting stays NULL, as every row before it is.
            goal_controls_json: (!meta.goal_controls.is_empty())
                .then(|| serde_json::to_string(&meta.goal_controls))
                .transpose()?,
            // Nothing delivered stays NULL, as every row before ADR-242 is.
            instructions_json: (!meta.instructions.is_empty())
                .then(|| serde_json::to_string(&meta.instructions))
                .transpose()?,
            checkout_json: meta
                .checkout
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
            on_pull_request: i64::from(meta.on_pull_request),
        })
    }

    /// Upserts the row on any connection (a pooled one or a transaction's).
    async fn write_on(&self, conn: &mut sqlx::SqliteConnection) -> Result<(), JournalError> {
        // The provider turns live in their own table (ADR-124). NULL here
        // also retires an older daemon's map, once the table holds the same
        // turns.
        let provider_turns_json: Option<String> = None;
        sqlx::query(
        "INSERT INTO daemon_threads
            (thread_id, host, harness, title, title_source, workspace_path, model, created_at, usage_json, resume_id, runtime_mode, reasoning_effort, fast, model_fast_json, advertised_models_json, worktree_json, parent_thread_id, subagent_id, agent_id, agent_fingerprint, parked_json, queued_json, claimed_json, imported_json, rewind_json, worktree_identity_json, provider_turns_json, forked_json, handoff_pending, switch_generation, chat, start_id, context_json, reported_model, effort_named, previous_harnesses_json, side_chat_of, restart_json, moves_json, group_json, goal_json, goal_controls_json, instructions_json, checkout_json, on_pull_request)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(thread_id) DO UPDATE SET
            host = excluded.host,
            harness = excluded.harness,
            title = excluded.title,
            title_source = excluded.title_source,
            workspace_path = excluded.workspace_path,
            model = excluded.model,
            usage_json = excluded.usage_json,
            resume_id = excluded.resume_id,
            runtime_mode = excluded.runtime_mode,
            reasoning_effort = excluded.reasoning_effort,
            fast = excluded.fast,
            model_fast_json = excluded.model_fast_json,
            advertised_models_json = excluded.advertised_models_json,
            worktree_json = excluded.worktree_json,
            parent_thread_id = excluded.parent_thread_id,
            subagent_id = excluded.subagent_id,
            agent_id = excluded.agent_id,
            agent_fingerprint = excluded.agent_fingerprint,
            parked_json = excluded.parked_json,
            imported_json = excluded.imported_json,
            rewind_json = excluded.rewind_json,
            worktree_identity_json = excluded.worktree_identity_json,
            provider_turns_json = excluded.provider_turns_json,
            queued_json = excluded.queued_json,
            claimed_json = excluded.claimed_json,
            forked_json = excluded.forked_json,
            handoff_pending = excluded.handoff_pending,
            switch_generation = excluded.switch_generation,
            chat = excluded.chat,
            start_id = excluded.start_id,
            context_json = excluded.context_json,
            reported_model = excluded.reported_model,
            effort_named = excluded.effort_named,
            previous_harnesses_json = excluded.previous_harnesses_json,
            side_chat_of = excluded.side_chat_of,
            restart_json = excluded.restart_json,
            moves_json = excluded.moves_json,
            group_json = excluded.group_json,
            goal_json = excluded.goal_json,
            goal_controls_json = excluded.goal_controls_json,
            instructions_json = excluded.instructions_json,
            checkout_json = excluded.checkout_json,
            on_pull_request = excluded.on_pull_request",
        )
        .bind(&self.thread_id)
        .bind(&self.host)
        .bind(&self.harness)
        .bind(&self.title)
        .bind(self.title_source)
        .bind(&self.workspace_path)
        .bind(&self.model)
        .bind(&self.created_at)
        .bind(&self.usage_json)
        .bind(&self.resume_id)
        .bind(&self.runtime_mode)
        .bind(&self.reasoning_effort)
        .bind(self.fast)
        .bind(&self.model_fast_json)
        .bind(&self.advertised_models_json)
        .bind(&self.worktree_json)
        .bind(&self.parent_thread_id)
        .bind(&self.subagent_id)
        .bind(&self.agent_id)
        .bind(&self.agent_fingerprint)
        .bind(&self.parked_json)
        .bind(&self.queued_json)
        .bind(&self.claimed_json)
        .bind(&self.imported_json)
        .bind(&self.rewind_json)
        .bind(&self.worktree_identity_json)
        .bind(provider_turns_json)
        .bind(&self.forked_json)
        .bind(self.handoff_pending)
        .bind(self.switch_generation)
        .bind(self.chat)
        .bind(&self.start_id)
        .bind(&self.context_json)
        .bind(&self.reported_model)
        .bind(self.effort_named)
        .bind(&self.previous_harnesses_json)
        .bind(&self.side_chat_of)
        .bind(&self.restart_json)
        .bind(&self.moves_json)
        .bind(&self.group_json)
        .bind(&self.goal_json)
        .bind(&self.goal_controls_json)
        .bind(&self.instructions_json)
        .bind(&self.checkout_json)
        .bind(self.on_pull_request)
        .execute(&mut *conn)
        .await?;
        Ok(())
    }
}

/// A 128-bit fingerprint of what a value hashes, through SHA-256.
///
/// Two different rows sharing one is not a practical concern, and the cache
/// it serves only ever skips a write when the fingerprints are equal.
pub(crate) fn fingerprint(value: &impl std::hash::Hash) -> [u8; 16] {
    use sha2::{Digest, Sha256};
    struct Sha(Sha256);
    impl std::hash::Hasher for Sha {
        fn write(&mut self, bytes: &[u8]) {
            self.0.update(bytes);
        }
        fn finish(&self) -> u64 {
            // Never read: the digest is taken whole below.
            0
        }
    }
    let mut hasher = Sha(Sha256::new());
    value.hash(&mut hasher);
    let digest = hasher.0.finalize();
    let mut print = [0u8; 16];
    print.copy_from_slice(&digest[..16]);
    print
}

/// Provider boundaries have their own keys. Only the thread row is cached.
type RowPrint = [u8; 16];

struct RowPlan {
    values: ThreadRowValues,
    print: RowPrint,
}

impl RowPlan {
    fn of(meta: &ThreadMeta) -> Result<Self, JournalError> {
        let values = ThreadRowValues::of(meta)?;
        let print = fingerprint(&values);
        Ok(Self { values, print })
    }
}

/// A pause between an append's commit and its cache update (tests).
#[cfg(test)]
#[derive(Debug, Default)]
pub(crate) struct CommitPause {
    committed: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

/// The row cache: each thread's [`RowPrint`] as last committed.
type WrittenRows = HashMap<ThreadId, RowPrint>;

/// How a write that could touch a thread row ended.
enum RowOutcome {
    /// Committed; `row` says whether the row's own columns were written.
    Committed { row: bool },
    /// Rolled back on purpose: the row is as it was.
    Untouched,
    /// Failed: the row is in doubt until the next full write.
    Failed,
}

/// Writes the planned row unless `previous`, the cached fingerprint, says the
/// disk already holds it.
///
/// The first write moves an older daemon's inline map in the same
/// transaction, before clearing the column. The keyed rows win on overlap.
async fn write_thread_row_on(
    conn: &mut sqlx::SqliteConnection,
    previous: Option<&RowPrint>,
    meta: &ThreadMeta,
    plan: &RowPlan,
) -> Result<bool, JournalError> {
    let thread_id = &meta.thread_id;
    let row_changed = previous != Some(&plan.print);
    if previous.is_none() && !matches!(meta.provider_turns, ProviderTurns::Replace(_)) {
        sqlx::query(
            "INSERT OR IGNORE INTO daemon_provider_turns (thread_id, turn_id, record_json)
             SELECT t.thread_id, j.key, j.value
             FROM daemon_threads t, json_each(
                 CASE WHEN json_valid(t.provider_turns_json) THEN t.provider_turns_json END
             ) j
             WHERE t.thread_id = ? AND j.type = 'object' AND typeof(j.key) = 'text'",
        )
        .bind(thread_id.as_str())
        .execute(&mut *conn)
        .await?;
    }
    if row_changed {
        plan.values.write_on(conn).await?;
    }
    match &meta.provider_turns {
        ProviderTurns::Unchanged => {}
        ProviderTurns::Accepted(turn_id, record) => {
            insert_provider_turn_on(
                conn,
                thread_id,
                turn_id.as_str(),
                &serde_json::to_string(record)?,
            )
            .await?;
        }
        ProviderTurns::Remove(turns) => {
            sqlx::query("DELETE FROM daemon_provider_turns WHERE thread_id = ? AND turn_id IN (SELECT value FROM json_each(?))")
                .bind(thread_id.as_str())
                .bind(serde_json::to_string(turns)?)
                .execute(&mut *conn)
                .await?;
        }
        ProviderTurns::Replace(turns) => {
            sqlx::query("DELETE FROM daemon_provider_turns WHERE thread_id = ?")
                .bind(thread_id.as_str())
                .execute(&mut *conn)
                .await?;
            for (turn_id, record) in turns {
                insert_provider_turn_on(conn, thread_id, turn_id, &serde_json::to_string(record)?)
                    .await?;
            }
        }
    }
    Ok(row_changed)
}

async fn insert_provider_turn_on(
    conn: &mut sqlx::SqliteConnection,
    thread_id: &ThreadId,
    turn_id: &str,
    record_json: &str,
) -> Result<(), JournalError> {
    sqlx::query(
        "INSERT INTO daemon_provider_turns (thread_id, turn_id, record_json) VALUES (?, ?, ?)
         ON CONFLICT(thread_id, turn_id) DO UPDATE SET record_json = excluded.record_json",
    )
    .bind(thread_id.as_str())
    .bind(turn_id)
    .bind(record_json)
    .execute(&mut *conn)
    .await?;
    Ok(())
}

/// The JSON a wire event is stored as.
///
/// A thread summary's suggested next prompt (ADR-143) is daemon memory: it is
/// published live but never written down, so a prediction the person never
/// took does not sit on disk, and a summary replayed after a restart cannot
/// offer one the daemon no longer holds.
fn stored_event_json(event: &Event) -> Result<String, serde_json::Error> {
    match event {
        Event::ThreadUpserted(summary) if summary.suggested_prompt.is_some() => {
            let mut summary = summary.clone();
            summary.suggested_prompt = None;
            serde_json::to_string(&Event::ThreadUpserted(summary))
        }
        _ => serde_json::to_string(event),
    }
}

async fn read_head(reader: &mut sqlx::SqliteConnection) -> Result<u64, JournalError> {
    let head: Option<i64> = sqlx::query_scalar("SELECT MAX(seq) FROM daemon_wire_events")
        .fetch_one(reader)
        .await?;
    Ok(head.unwrap_or(0) as u64)
}

/// Inserts wire events on any connection and returns their global sequences.
async fn append_wire_on(
    conn: &mut sqlx::SqliteConnection,
    thread_id: &ThreadId,
    wire: &[Event],
) -> Result<Vec<u64>, JournalError> {
    let recorded_at = Utc::now().to_rfc3339();
    let mut seqs = Vec::with_capacity(wire.len());
    for event in wire {
        let event_json = stored_event_json(event)?;
        let result = sqlx::query(
            "INSERT INTO daemon_wire_events (thread_id, event_json, recorded_at, boot_tracked) VALUES (?, ?, ?, 1)",
        )
        .bind(thread_id.as_str())
        .bind(event_json)
        .bind(&recorded_at)
        .execute(&mut *conn)
        .await?;
        seqs.push(result.last_insert_rowid() as u64);
    }
    Ok(seqs)
}

/// Whether one record is a message the person wrote.
fn is_user_prompt(item: &JournaledItem) -> bool {
    matches!(
        item,
        JournaledItem::Item {
            item,
            ..
        } if is_user_message(item)
    )
}

/// Whether one streamed item is a message the person wrote.
fn is_user_message(item: &Item) -> bool {
    matches!(
        item,
        Item::Message {
            role: rein_protocol::MessageRole::User,
            ..
        }
    )
}

/// The turn a thread-only row belongs to: the open turn when there is one,
/// otherwise the newest turn the journal holds.
fn attach_turn(turns: &mut [JournaledTurn], open: Option<usize>) -> Option<&mut JournaledTurn> {
    match open {
        Some(index) => turns.get_mut(index),
        None => turns.last_mut(),
    }
}

/// Folds a subagent lifecycle event into the delegated row it describes.
///
/// The spawn row is copied from `Item::Delegated` as it was when the child
/// started; the later events carry the child's real final state. A fork must
/// show that final state, not a child that is forever "thinking".
fn fold_subagent(turns: &mut [JournaledTurn], view: &rein_protocol::SubagentView) {
    for turn in turns.iter_mut().rev() {
        for item in turn.items.iter_mut().rev() {
            if let JournaledItem::Item { item, .. } = item
                && let Item::Delegated {
                    subagent_id,
                    thread_id,
                    state,
                    agent_state,
                    ..
                } = item
                && *subagent_id == view.subagent_id
            {
                *state = view.state;
                *agent_state = view.agent_state;
                if view.child_thread_id.is_some() {
                    *thread_id = view.child_thread_id.clone();
                }
                return;
            }
        }
    }
}

/// The index of `turn_id` in `turns`, appending an empty turn when this event
/// is the first one the journal holds for it.
fn turn_index(
    positions: &mut HashMap<TurnId, usize>,
    turns: &mut Vec<JournaledTurn>,
    turn_id: &rein_protocol::TurnId,
) -> usize {
    match positions.get(turn_id) {
        Some(index) => *index,
        None => {
            positions.insert(turn_id.clone(), turns.len());
            turns.push(JournaledTurn {
                turn_id: turn_id.clone(),
                started_at: None,
                items: Vec::new(),
                item_seqs: Vec::new(),
                started_seq: None,
                completed_seq: None,
                lost_prompt: false,
                status: None,
                usage: None,
                changes: None,
                copied: false,
                native_turn_id: None,
                steers: Vec::new(),
            });
            turns.len() - 1
        }
    }
}

/// Where [`Journal::compact_deltas`] stopped, in `daemon_journal_meta`.
const DELTAS_COMPACTED_THROUGH: &str = "deltas_compacted_through";

async fn delta_cursor(conn: &mut sqlx::SqliteConnection) -> Result<i64, JournalError> {
    let after: i64 =
        sqlx::query_scalar::<_, String>("SELECT value FROM daemon_journal_meta WHERE key = ?")
            .bind(DELTAS_COMPACTED_THROUGH)
            .fetch_optional(&mut *conn)
            .await?
            .and_then(|value| value.parse().ok())
            .unwrap_or(0);
    Ok(after)
}

struct Completion {
    seq: i64,
    // Keep the cursor even for a damaged event, never a deletion key.
    reply: Option<(ThreadId, TurnId, String)>,
}

/// A completed message never changes. Only another compactor moving the
/// cursor can invalidate this discovery before the write.
async fn completed_messages(
    conn: &mut sqlx::SqliteConnection,
    after: i64,
    through: i64,
    limit: usize,
) -> Result<Vec<Completion>, JournalError> {
    // The completed messages walk their own partial index (ADR-110) in
    // sequence order, so a pass reads only finished messages, never the
    // deltas between them.
    let mut rows = sqlx::query(
        "SELECT seq, thread_id, event_json
           FROM daemon_wire_events INDEXED BY idx_daemon_wire_events_messages
          WHERE json_extract(event_json, '$.type') = 'item_completed'
            AND json_extract(event_json, '$.item.kind') = 'message'
            AND seq > ?1 AND seq <= ?2
          ORDER BY seq
          LIMIT ?3",
    )
    .bind(after)
    .bind(through)
    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
    .fetch(&mut *conn);
    use futures::TryStreamExt as _;
    let mut completed = Vec::new();
    while let Some(row) = rows.try_next().await? {
        let reply = match row
            .try_get::<&str, _>("event_json")
            .ok()
            .and_then(|value| serde_json::from_str::<Event>(value).ok())
        {
            Some(Event::ItemCompleted {
                thread_id,
                turn_id,
                item: Item::Message { item_id, text, .. },
                ..
            }) if !text.is_empty()
                && row.try_get::<&str, _>("thread_id")? == thread_id.as_str() =>
            {
                Some((thread_id, turn_id, item_id))
            }
            _ => None,
        };
        completed.push(Completion {
            seq: row.try_get("seq")?,
            reply,
        });
    }
    Ok(completed)
}

async fn compact_deltas_on(
    held: &HashSet<ThreadId>,
    conn: &mut sqlx::SqliteConnection,
    after: i64,
    completed: Vec<Completion>,
    limit: usize,
) -> Result<DeltaCompaction, JournalError> {
    let mut done = DeltaCompaction::default();
    let mut last = after;
    for Completion { seq, reply } in completed {
        last = seq;
        done.walked += 1;
        let Some((thread_id, turn_id, item_id)) = reply else {
            continue;
        };
        if held.contains(&thread_id) {
            continue;
        }
        // Every delta of this reply in this turn before its completion, but
        // the first. Matching the turn too keeps a provider that reuses item
        // ids across turns from losing another reply's first delta.
        done.removed += sqlx::query(
            "DELETE FROM daemon_wire_events WHERE seq IN (
                 SELECT seq FROM daemon_wire_events INDEXED BY idx_daemon_wire_events_deltas
                  WHERE thread_id = ?1
                    AND json_extract(event_json, '$.item_id') = ?2
                    AND json_extract(event_json, '$.type') = 'message_delta'
                    AND seq < ?3
                    AND json_extract(event_json, '$.turn_id') = ?4
                  ORDER BY seq
                  LIMIT -1 OFFSET 1)",
        )
        .bind(thread_id.as_str())
        .bind(&item_id)
        .bind(seq)
        .bind(turn_id.as_str())
        .execute(&mut *conn)
        .await?
        .rows_affected();
        if done.removed >= DELTA_COMPACTION_ROWS {
            // The cursor stops at this reply; the next batch goes on from it.
            done.more = true;
            break;
        }
    }
    if done.walked >= limit as u64 {
        done.more = true;
    }
    if last > after {
        sqlx::query(
            "INSERT INTO daemon_journal_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(DELTAS_COMPACTED_THROUGH)
        .bind(last.to_string())
        .execute(&mut *conn)
        .await?;
    }
    Ok(done)
}

/// The summaries at or below `?1` that a newer summary of the same thread
/// replaced, at most `?2` of them (ADR-124).
///
/// Both conditions repeat the partial index's own `WHERE`, and the outer walk
/// names it, so SQLite reads only summaries: left to itself it would walk
/// every event below the horizon by key and parse each one. The newer-one
/// probe is one index seek per summary.
const REPLACED_SUMMARIES: &str = "SELECT old.seq, old.thread_id FROM daemon_wire_events AS old
           INDEXED BY idx_daemon_wire_events_summaries
     WHERE json_extract(old.event_json, '$.type') = 'thread_upserted'
       AND old.seq <= ?1
       AND old.thread_id NOT IN (SELECT value FROM json_each(?3))
       AND EXISTS (
         SELECT 1 FROM daemon_wire_events AS newer
          WHERE newer.thread_id = old.thread_id
            AND newer.seq > old.seq
            AND json_extract(newer.event_json, '$.type') = 'thread_upserted')
     LIMIT ?2";

// The app keeps its list and cursor for 30 days after last use. Count
// from closure, since a long-running daemon may have served a cursor
// just before it stopped. Also keep the latest runs across clock jumps.
const CURSOR_LIFETIME: chrono::TimeDelta = chrono::TimeDelta::days(30);
const RECENT_BOOTS: i64 = 128;

impl SqliteJournal {
    async fn begin_boot_at(&self, id: &str, now: DateTime<Utc>) -> Result<(), JournalError> {
        // A backup contains one open run. Its last provable event is the
        // head in that copy, even if the original kept appending afterwards.
        let mut tx = self.pool.begin().await?;
        // On upgrade give undated boundaries a full window, without
        // extending the sequence any of them already certified.
        sqlx::query(
            "UPDATE daemon_boots SET closed_at = ?, through_seq = COALESCE(
                 through_seq, (SELECT COALESCE(MAX(seq), 0) FROM daemon_wire_events))
             WHERE closed_at IS NULL",
        )
        .bind(now.timestamp_millis())
        .execute(&mut *tx)
        .await?;
        // There is no open row until the INSERT below. A busy month can
        // span more than RECENT_BOOTS restarts. Only older runs may go.
        sqlx::query(
            "DELETE FROM daemon_boots WHERE closed_at < ?
             AND rowid <= (SELECT rowid FROM daemon_boots ORDER BY rowid DESC LIMIT 1 OFFSET ?)",
        )
        .bind((now - CURSOR_LIFETIME).timestamp_millis())
        .bind(RECENT_BOOTS)
        .execute(&mut *tx)
        .await?;
        sqlx::query("INSERT INTO daemon_boots (boot_id) VALUES (?)")
            .bind(id)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(())
    }

    fn compaction_holds(&self) -> std::sync::Arc<HashSet<ThreadId>> {
        self.compaction_holds
            .read()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
    }
}

fn decode_thread(
    row: &sqlx::sqlite::SqliteRow,
    thread_id: &str,
) -> Result<ThreadMeta, JournalError> {
    let recovery = upkeep::Recovery::decode(row)?;
    let host: String = row.try_get("host")?;
    let harness: String = row.try_get("harness")?;
    let usage_json: String = row.try_get("usage_json")?;
    let created_at: String = row.try_get("created_at")?;
    let runtime_mode: String = row.try_get("runtime_mode")?;
    let worktree_json: Option<String> = row.try_get("worktree_json")?;
    let workspace_path: String = row.try_get("workspace_path")?;
    let recorded = row
        .try_get::<Option<String>, _>("checkout_json")?
        .and_then(|json| serde_json::from_str::<ThreadCheckout>(&json).ok());
    // An older daemon moved the thread out of the folder: a pull
    // request's code stayed there too (ADR-266).
    let left = recorded
        .as_ref()
        .is_some_and(|checkout| !checkout.path.is_empty() && checkout.path != workspace_path);
    let checkout = recorded.filter(|checkout| checkout.path == workspace_path);
    let created_at = DateTime::parse_from_rfc3339(&created_at)
        .map(|value| value.with_timezone(&Utc))
        .unwrap_or_else(|_| Utc::now());
    Ok(ThreadMeta {
        thread_id: ThreadId::new(thread_id),
        parent_thread_id: row
            .try_get::<Option<String>, _>("parent_thread_id")?
            .map(ThreadId::new),
        subagent_id: row
            .try_get::<Option<String>, _>("subagent_id")?
            .map(SubagentId::new),
        host: HostId::new(host),
        harness: serde_json::from_str(&format!("\"{harness}\""))?,
        agent_id: row.try_get("agent_id")?,
        title: row.try_get("title")?,
        title_source: TitleSource::parse(
            &row.try_get::<String, _>("title_source")
                .unwrap_or_else(|_| "prompt".to_owned()),
        ),
        workspace_path,
        model: row.try_get("model")?,
        reported_model: row
            .try_get::<Option<String>, _>("reported_model")
            .unwrap_or(None),
        effort_named: row
            .try_get::<Option<i64>, _>("effort_named")
            .unwrap_or(None)
            .map(|named| named != 0),
        runtime_mode: serde_json::from_str(&format!("\"{runtime_mode}\""))?,
        reasoning_effort: row.try_get("reasoning_effort")?,
        fast: row.try_get::<i64, _>("fast")? != 0,
        model_fast: row
            .try_get::<Option<String>, _>("model_fast_json")?
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default(),
        advertised_models: row
            .try_get::<Option<String>, _>("advertised_models_json")?
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default(),
        worktree: worktree_json
            .and_then(|json| serde_json::from_str(&json).ok())
            .flatten(),
        created_at,
        usage: serde_json::from_str(&usage_json).unwrap_or_default(),
        context: row
            .try_get::<Option<String>, _>("context_json")
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok()),
        resume_id: row.try_get("resume_id")?,
        agent_fingerprint: row.try_get("agent_fingerprint")?,
        parked: recovery.parked,
        queued: recovery.queued,
        claimed: recovery.claimed,
        imported: row
            .try_get::<Option<String>, _>("imported_json")?
            .and_then(|json| serde_json::from_str(&json).ok()),
        pending_rewind: recovery.pending_rewind,
        worktree_identity: row
            .try_get::<Option<String>, _>("worktree_identity_json")?
            .and_then(|json| serde_json::from_str(&json).ok()),
        provider_turns: ProviderTurns::Unchanged,
        forked_from: row
            .try_get::<Option<String>, _>("forked_json")?
            .and_then(|json| serde_json::from_str(&json).ok()),
        handoff_pending: row.try_get::<i64, _>("handoff_pending")? != 0,
        switch_generation: row.try_get::<i64, _>("switch_generation").unwrap_or(0) as u64,
        chat: row.try_get::<i64, _>("chat").unwrap_or(0) != 0,
        start_id: row.try_get::<Option<String>, _>("start_id").unwrap_or(None),
        previous_harnesses: row
            .try_get::<Option<String>, _>("previous_harnesses_json")
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default(),
        side_chat_of: row
            .try_get::<Option<String>, _>("side_chat_of")
            .unwrap_or(None)
            .map(ThreadId::new),
        restart: recovery.restart,
        moves: recovery.moves,
        // An older daemon's row has no column, so no group (ADR-145).
        group: row
            .try_get::<Option<String>, _>("group_json")
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok()),
        goal: recovery.goal,
        goal_controls: recovery.goal_controls,
        // An older daemon's row has no column: nothing known.
        instructions: row
            .try_get::<Option<String>, _>("instructions_json")
            .ok()
            .flatten()
            .and_then(|json| serde_json::from_str(&json).ok())
            .unwrap_or_default(),
        checkout,
        on_pull_request: row.try_get::<i64, _>("on_pull_request")? != 0 && !left,
    })
}

pub(crate) async fn retry_meta(
    pool: &SqlitePool,
    id: &ThreadId,
) -> Result<ThreadMeta, JournalError> {
    let row = sqlx::query("SELECT thread_id, host, harness, title, title_source, workspace_path, model, created_at, usage_json, resume_id, runtime_mode, reasoning_effort, fast, model_fast_json, advertised_models_json, worktree_json, parent_thread_id, subagent_id, agent_id, agent_fingerprint, parked_json, queued_json, claimed_json, imported_json, rewind_json, worktree_identity_json, forked_json, handoff_pending, switch_generation, chat, start_id, context_json, reported_model, effort_named, previous_harnesses_json, side_chat_of, restart_json, moves_json, group_json, goal_json, goal_controls_json, instructions_json, checkout_json, on_pull_request, provider_turns_json FROM daemon_threads WHERE thread_id=?")
        .bind(id.as_str())
        .fetch_one(pool)
        .await?;
    let meta = decode_thread(&row, id.as_str())?;
    // Retry is read-only. Verify any saved boundaries without staging
    // provider writes on the restored record (ADR-300).
    if let Some(json) = row.try_get::<Option<&str>, _>("provider_turns_json")? {
        serde_json::from_str::<HashMap<String, ProviderTurnRecord>>(json)?;
    }
    use futures::TryStreamExt as _;
    let mut turns =
        sqlx::query("SELECT record_json FROM daemon_provider_turns WHERE thread_id = ?")
            .bind(id.as_str())
            .fetch(pool);
    while let Some(turn) = turns.try_next().await? {
        serde_json::from_str::<ProviderTurnRecord>(turn.try_get("record_json")?)?;
    }
    Ok(meta)
}

#[async_trait]
impl Journal for SqliteJournal {
    fn set_compaction_holds(&self, ids: HashSet<ThreadId>) {
        *self
            .compaction_holds
            .write()
            .unwrap_or_else(|e| e.into_inner()) = std::sync::Arc::new(ids);
    }

    async fn backfill_event_headers(&self) -> Result<bool, JournalError> {
        self.backfill_headers().await
    }

    async fn ensure_receipt_index(&self) -> Result<(), JournalError> {
        sqlx::query("CREATE INDEX IF NOT EXISTS idx_daemon_receipts_expiry ON daemon_send_receipts(recorded_at)")
            .execute(&self.pool).await?;
        Ok(())
    }

    async fn compact_summaries(&self, through: u64, limit: usize) -> Result<u64, JournalError> {
        self.ensure_summary_index().await?;
        // One indexed lookup and decode per owner, even if that thread
        // accounts for the entire batch. Keep the check and the deletion
        // together. A damaged replacement must not fill every future batch.
        let mut held = self.compaction_holds().as_ref().clone();
        let mut removed = 0;
        let mut remaining = limit;
        while remaining > 0 {
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            let rows = sqlx::query(&format!(
                "SELECT batch.thread_id, json_group_array(batch.seq) AS older,
                    (SELECT event_json FROM daemon_wire_events AS latest
                     WHERE latest.thread_id=batch.thread_id
                       AND json_extract(latest.event_json, '$.type')='thread_upserted'
                     ORDER BY latest.seq DESC LIMIT 1) AS replacement
                 FROM ({REPLACED_SUMMARIES}) AS batch GROUP BY batch.thread_id"
            ))
            .bind(i64::try_from(through).unwrap_or(i64::MAX))
            .bind(i64::try_from(remaining).unwrap_or(i64::MAX))
            .bind(serde_json::to_string(&held)?)
            .fetch_all(&mut *tx)
            .await?;
            let mut candidates = 0;
            let mut deletions = Vec::new();
            for row in rows {
                let owner = ThreadId::new(row.try_get::<String, _>("thread_id")?);
                let older: Vec<i64> = serde_json::from_str(row.try_get("older")?)?;
                candidates += older.len();
                if matches!(row.try_get::<&str,_>("replacement").ok()
                    .and_then(|json|serde_json::from_str::<Event>(json).ok()),
                    Some(Event::ThreadUpserted(summary)) if summary.thread_id==owner)
                {
                    deletions.extend(older);
                } else {
                    held.insert(owner);
                }
            }
            if !deletions.is_empty() {
                removed += sqlx::query(
                    "DELETE FROM daemon_wire_events WHERE seq IN (SELECT value FROM json_each(?))",
                )
                .bind(serde_json::to_string(&deletions)?)
                .execute(&mut *tx)
                .await?
                .rows_affected();
            }
            tx.commit().await?;
            if candidates < remaining {
                break;
            }
            remaining -= deletions.len();
        }
        WriteCounts::add(&self.counts.pruned_wire_events, removed);
        Ok(removed)
    }

    async fn tail_cut(
        &self,
        thread_id: &ThreadId,
        after: u64,
        before: Option<u64>,
        turns: usize,
        floor: Option<u64>,
    ) -> Result<Option<u64>, JournalError> {
        let after = i64::try_from(after).unwrap_or(i64::MAX);
        let mut below = before.map_or(i64::MAX, |before| i64::try_from(before).unwrap_or(i64::MAX));
        let mut scan = TailScan::new(turns, floor);
        // Newest first, a batch at a time, so a long thread is read only as
        // far back as its tail reaches. Only the tags are parsed.
        loop {
            let rows = sqlx::query(
                "SELECT seq, kind, turn_id, rewound
                   FROM daemon_wire_with_headers
                  WHERE thread_id = ?1 AND seq > ?2 AND seq < ?3
                  ORDER BY seq DESC
                  LIMIT ?4",
            )
            .bind(thread_id.as_str())
            .bind(after)
            .bind(below)
            .bind(TAIL_SCAN_BATCH)
            .fetch_all(&self.reader)
            .await?;
            let fetched = rows.len();
            for row in rows {
                let seq: i64 = row.try_get("seq")?;
                below = seq;
                let kind: Option<String> = row.try_get("kind")?;
                let turn: Option<String> = row.try_get("turn_id")?;
                let rewound = match row.try_get::<Option<String>, _>("rewound")? {
                    Some(item_id) if kind.as_deref() == Some("thread_rewound") => {
                        self.message_seq(thread_id, &item_id).await?
                    }
                    _ => None,
                };
                if let Some(cut) = scan.row(
                    u64::try_from(seq).unwrap_or(0),
                    kind.as_deref().unwrap_or(""),
                    turn.as_deref(),
                    rewound,
                ) {
                    return Ok(Some(cut));
                }
            }
            if fetched < TAIL_SCAN_BATCH as usize {
                return Ok(scan.finish());
            }
        }
    }

    async fn read_window(
        &self,
        thread_id: &ThreadId,
        after: u64,
        before: Option<u64>,
        limits: Option<(usize, usize)>,
        skip_summaries: bool,
    ) -> Result<TranscriptPage, JournalError> {
        let before = before.map_or(i64::MAX, |before| i64::try_from(before).unwrap_or(i64::MAX));
        let (max_events, max_bytes) = limits.unwrap_or((usize::MAX, usize::MAX));
        let rows = self
            .page_rows_below(
                thread_id,
                after,
                before,
                max_events.min(i64::MAX as usize),
                max_bytes.min(i64::MAX as usize),
                skip_summaries,
            )
            .await?;
        let mut more = false;
        let mut through = None;
        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            if row.stopped {
                more = true;
                continue;
            }
            through = Some(row.seq);
            if row.skipped {
                continue;
            }
            let Some(event_json) = row.event_json else {
                continue;
            };
            events.push(WireEvent {
                seq: row.seq,
                thread_id: thread_id.clone(),
                event: owned_event(&event_json, thread_id)?,
            });
        }
        self.protect_answers(&mut events).await?;
        Ok(TranscriptPage {
            events,
            more,
            through,
        })
    }

    async fn unresolved_guest_requests(
        &self,
        thread_id: &ThreadId,
        below: u64,
        waiting: &[String],
    ) -> Result<Vec<WireEvent>, JournalError> {
        self.waiting_guest_rows(thread_id, below, waiting).await
    }

    async fn first_open_wait(
        &self,
        thread_id: &ThreadId,
        approvals: &[String],
        secrets: &[String],
    ) -> Result<Option<u64>, JournalError> {
        self.lowest_open_card(thread_id, approvals, secrets).await
    }

    async fn compact_tool_calls(&self, through: u64) -> Result<ToolCallCompaction, JournalError> {
        self.drop_superseded_tool_calls(through).await
    }

    async fn space(&self) -> Result<Option<(std::path::PathBuf, StoreSpace)>, JournalError> {
        self.file_space().await
    }

    async fn reclaim_space(&self) -> Result<(), JournalError> {
        self.rebuild_file().await
    }

    async fn release_free_space(&self) -> Result<bool, JournalError> {
        self.release_pages().await
    }

    async fn compact_deltas(
        &self,
        through: u64,
        limit: usize,
    ) -> Result<DeltaCompaction, JournalError> {
        self.ensure_delta_index().await?;
        let through = i64::try_from(through).unwrap_or(i64::MAX);
        loop {
            let (after, completed) = {
                let mut reader = self.reader.acquire().await?;
                let after = delta_cursor(&mut reader).await?;
                if after >= through || limit == 0 {
                    return Ok(DeltaCompaction::default());
                }
                (
                    after,
                    completed_messages(&mut reader, after, through, limit).await?,
                )
            };
            if completed.is_empty() {
                return Ok(DeltaCompaction::default());
            }
            // Release the reader before taking the writer, even in memory
            // where they share one connection. On cancellation sqlx rolls
            // back the deletes together with the cursor.
            let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
            if delta_cursor(&mut tx).await? != after {
                tx.rollback().await?;
                continue;
            }
            let done =
                compact_deltas_on(&self.compaction_holds(), &mut tx, after, completed, limit)
                    .await?;
            tx.commit().await?;
            WriteCounts::add(&self.counts.pruned_wire_events, done.removed);
            return Ok(done);
        }
    }

    fn recovery_reader(&self) -> Option<&SqlitePool> {
        Some(&self.reader)
    }

    async fn prepare_delta_compaction(&self) -> Result<(), JournalError> {
        self.ensure_delta_index().await
    }

    fn sql_reader(&self) -> Option<&SqlitePool> {
        Some(&self.reader)
    }

    fn sql_pool(&self) -> Option<&SqlitePool> {
        Some(&self.pool)
    }

    async fn migration_applied(&self, name: &str) -> Result<bool, JournalError> {
        let applied: Option<String> =
            sqlx::query_scalar("SELECT name FROM daemon_migrations WHERE name = ?")
                .bind(name)
                .fetch_optional(&self.pool)
                .await?;
        Ok(applied.is_some())
    }

    async fn mark_migration_applied(&self, name: &str) -> Result<(), JournalError> {
        sqlx::query("INSERT OR IGNORE INTO daemon_migrations (name, applied_at) VALUES (?, ?)")
            .bind(name)
            .bind(Utc::now().to_rfc3339())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn migration_started(
        &self,
        name: &str,
        now: DateTime<Utc>,
    ) -> Result<DateTime<Utc>, JournalError> {
        // A separate row, so the start never reads as the migration having
        // finished.
        let row = format!("{name}_started");
        sqlx::query("INSERT OR IGNORE INTO daemon_migrations (name, applied_at) VALUES (?, ?)")
            .bind(&row)
            .bind(now.to_rfc3339())
            .execute(&self.pool)
            .await?;
        let started: String =
            sqlx::query_scalar("SELECT applied_at FROM daemon_migrations WHERE name = ?")
                .bind(&row)
                .fetch_one(&self.pool)
                .await?;
        DateTime::parse_from_rfc3339(&started)
            .map(|at| at.with_timezone(&Utc))
            .map_err(|error| {
                JournalError::Migration(format!("{row} has an unreadable time: {error}"))
            })
    }

    async fn sync(&self) -> Result<(), JournalError> {
        // The log is only synced when it is copied into the database.
        sqlx::query("PRAGMA wal_checkpoint(PASSIVE)")
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn upsert_thread(&self, meta: &ThreadMeta) -> Result<(), JournalError> {
        let plan = RowPlan::of(meta)?;
        let mut written = self.written.lock().await;
        // Taken out for the write (see `settle_row`): a write dropped
        // midway leaves no fingerprint that could be stale.
        let previous = written.remove(&meta.thread_id);
        let result = async {
            let mut tx = self.pool.begin().await?;
            let row = write_thread_row_on(&mut tx, previous.as_ref(), meta, &plan).await?;
            tx.commit().await?;
            Ok::<_, JournalError>(row)
        }
        .await;
        let outcome = match &result {
            Ok(row) => RowOutcome::Committed { row: *row },
            Err(_) => RowOutcome::Failed,
        };
        self.settle_row(&mut written, &meta.thread_id, plan.print, previous, outcome);
        result.map(|_| ())
    }

    async fn owned_sessions(&self) -> Result<Vec<(HarnessKind, String)>, JournalError> {
        #[cfg(test)]
        self.ownership_reads
            .fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        // One statement sees both sides of a concurrent switch consistently.
        let rows = sqlx::query_as::<_, (String, String)>(
            "SELECT harness, resume_id FROM daemon_threads
             WHERE resume_id IS NOT NULL AND harness IN ('claude_code', 'codex')
             UNION SELECT harness, resume_id FROM daemon_retired_sessions",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|(kind, id)| Ok((decode_enum(&kind, "session harness")?, id)))
            .collect()
    }

    async fn owns_session(
        &self,
        source: rein_protocol::ImportSource,
        id: &str,
    ) -> Result<bool, JournalError> {
        let mut conn = self.pool.acquire().await?;
        owns_session_on(&mut conn, source.as_str(), id).await
    }

    async fn list_threads(&self) -> Result<Vec<ThreadMeta>, JournalError> {
        self.restore_threads(&mut Vec::new()).await
    }

    async fn restore_threads(
        &self,
        damaged: &mut Vec<QuarantinedThread>,
    ) -> Result<Vec<ThreadMeta>, JournalError> {
        let rows = sqlx::query(
            "SELECT thread_id, host, harness, title, title_source, workspace_path, model, created_at, usage_json, resume_id, runtime_mode, reasoning_effort, fast, model_fast_json, advertised_models_json, worktree_json, parent_thread_id, subagent_id, agent_id, agent_fingerprint, parked_json, queued_json, claimed_json, imported_json, rewind_json, worktree_identity_json, forked_json, handoff_pending, switch_generation, chat, start_id, context_json, reported_model, effort_named, previous_harnesses_json, side_chat_of, restart_json, moves_json, group_json, goal_json, goal_controls_json, instructions_json, checkout_json, on_pull_request
             FROM daemon_threads ORDER BY created_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;

        let mut metas = Vec::with_capacity(rows.len());
        for row in rows {
            let thread_id = match row.try_get::<Option<&str>, _>("thread_id") {
                Ok(Some(id)) if !id.is_empty() => id,
                Ok(_) | Err(sqlx::Error::ColumnDecode { .. }) => {
                    // This key names only a hold for this boot. Never turn a
                    // lossy decoding into the identity of a different thread.
                    let id = ThreadId::new_uuid_v7();
                    tracing::error!(%id, "unreadable thread id, reserving start and workspace");
                    damaged.push(QuarantinedThread::read(id, &row));
                    continue;
                }
                Err(error) => return Err(error.into()),
            };
            match decode_thread(&row, thread_id) {
                Ok(meta) => metas.push(meta),
                Err(error) if error.is_damaged_row() => {
                    tracing::error!(%thread_id, "thread quarantined during recovery (ADR-302)");
                    damaged.push(QuarantinedThread::read(ThreadId::new(thread_id), &row));
                }
                Err(error) => return Err(error),
            }
        }
        Ok(metas)
    }

    async fn provider_turn(
        &self,
        thread_id: &ThreadId,
        turn_id: &TurnId,
    ) -> Result<Option<ProviderTurnRecord>, JournalError> {
        // One snapshot even if the first write is moving an inline map.
        let json: Option<String> = sqlx::query_scalar(
            "SELECT record_json FROM daemon_provider_turns WHERE thread_id = ?1 AND turn_id = ?2
             UNION ALL
             SELECT j.value FROM daemon_threads t, json_each(
                 CASE WHEN json_valid(t.provider_turns_json) THEN t.provider_turns_json END
             ) j
             WHERE t.thread_id = ?1 AND j.key = ?2 AND j.type = 'object' LIMIT 1",
        )
        .bind(thread_id.as_str())
        .bind(turn_id.as_str())
        .fetch_optional(&self.reader)
        .await?;
        Ok(json.and_then(|json| match serde_json::from_str(&json) {
            Ok(record) => Some(record),
            Err(error) => {
                tracing::warn!(%error, %thread_id, "unreadable provider boundary, using handoff");
                None
            }
        }))
    }

    async fn append(
        &self,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
    ) -> Result<Vec<u64>, JournalError> {
        self.append_with_marks(meta, domain, wire, None, &[], None)
            .await
    }

    async fn append_receipted(
        &self,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
        pending_item: Option<&str>,
        steer_item: Option<&str>,
        receipt: &SendReceipt,
    ) -> Result<Vec<u64>, JournalError> {
        let steer: Vec<&str> = steer_item.into_iter().collect();
        self.append_with_marks(meta, domain, wire, pending_item, &steer, Some(receipt))
            .await
    }

    async fn record_send_receipt(
        &self,
        thread_id: &ThreadId,
        receipt: &SendReceipt,
    ) -> Result<(), JournalError> {
        let mut tx = self.pool.begin().await?;
        insert_send_receipt_on(&mut tx, thread_id, receipt).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn send_receipt(
        &self,
        thread_id: &ThreadId,
        client_message_id: &str,
        now: DateTime<Utc>,
    ) -> Result<Option<SendReceipt>, JournalError> {
        let row = sqlx::query(
            "SELECT turn_id, seq, queued_message_id, unrecorded, recorded_at
             FROM daemon_send_receipts
             WHERE thread_id = ? AND client_message_id = ? AND recorded_at >= ?",
        )
        .bind(thread_id.as_str())
        .bind(client_message_id)
        .bind(receipt_time(now - SEND_RECEIPT_TTL))
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let turn_id: String = row.try_get("turn_id")?;
        let seq: i64 = row.try_get("seq")?;
        let queued: Option<String> = row.try_get("queued_message_id")?;
        let unrecorded: i64 = row.try_get("unrecorded")?;
        let recorded_at: String = row.try_get("recorded_at")?;
        let recorded_at = DateTime::parse_from_rfc3339(&recorded_at)
            .map(|at| at.with_timezone(&Utc))
            .unwrap_or(now);
        Ok(Some(SendReceipt {
            client_message_id: client_message_id.to_owned(),
            turn_id: TurnId::new(turn_id),
            seq: seq as u64,
            queued_message_id: queued.map(rein_protocol::QueuedMessageId::new),
            unrecorded: unrecorded != 0,
            recorded_at,
        }))
    }

    async fn append_sent(
        &self,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
        item_id: &str,
    ) -> Result<Vec<u64>, JournalError> {
        self.append_with_marks(meta, domain, wire, Some(item_id), &[], None)
            .await
    }

    async fn append_steer(
        &self,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
        steer_item: &str,
    ) -> Result<Vec<u64>, JournalError> {
        self.append_with_marks(meta, domain, wire, None, &[steer_item], None)
            .await
    }

    async fn append_fork(
        &self,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
        steer_items: &[&str],
    ) -> Result<Vec<u64>, JournalError> {
        self.append_with_marks(meta, domain, wire, None, steer_items, None)
            .await
    }

    async fn append_wire(
        &self,
        thread_id: &ThreadId,
        wire: &[Event],
    ) -> Result<Vec<u64>, JournalError> {
        if wire.is_empty() {
            return Ok(Vec::new());
        }
        let mut conn = self.pool.acquire().await?;
        let seqs = append_wire_on(&mut conn, thread_id, wire).await?;
        self.count_commit(seqs.len());
        Ok(seqs)
    }

    async fn read_wire_since(
        &self,
        thread_id: &ThreadId,
        after: u64,
    ) -> Result<Vec<WireEvent>, JournalError> {
        #[cfg(test)]
        if after == 0 {
            self.whole_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let rows = sqlx::query(
            "SELECT seq, event_json FROM daemon_wire_events
             WHERE thread_id = ? AND seq > ? ORDER BY seq ASC",
        )
        .bind(thread_id.as_str())
        .bind(after as i64)
        .fetch_all(&self.reader)
        .await?;

        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let seq: i64 = row.try_get("seq")?;
            let event_json: String = row.try_get("event_json")?;
            events.push(WireEvent {
                seq: seq as u64,
                thread_id: thread_id.clone(),
                event: owned_event(&event_json, thread_id)?,
            });
        }
        self.protect_answers(&mut events).await?;
        Ok(events)
    }

    async fn threads_with_running_compaction(&self) -> Result<HashSet<ThreadId>, JournalError> {
        // The same expression as the partial index, so it is the one read:
        // only compaction records are decoded, across every thread at once.
        let rows = sqlx::query(
            "SELECT thread_id, event_json FROM daemon_wire_events
             WHERE json_extract(event_json, '$.type')
               IN ('compaction_recorded', 'compaction_updated')
             ORDER BY seq ASC",
        )
        .fetch_all(&self.reader)
        .await?;
        let mut by_thread: HashMap<ThreadId, Vec<Event>> = HashMap::new();
        for row in rows {
            let thread_id = ThreadId::new(row.try_get::<String, _>("thread_id")?);
            let event = owned_event(row.try_get("event_json")?, &thread_id)?;
            by_thread.entry(thread_id).or_default().push(event);
        }
        Ok(by_thread
            .into_iter()
            .filter(|(_, events)| !running_compactions(events).is_empty())
            .map(|(thread_id, _)| thread_id)
            .collect())
    }

    async fn read_native_subagent_updates(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<WireEvent>, JournalError> {
        // The same expression as the partial index, so it is the one read.
        let rows = sqlx::query(
            "SELECT seq, event_json FROM daemon_wire_events
             WHERE thread_id = ?
               AND json_extract(event_json, '$.type') = 'native_subagent_updated'
             ORDER BY seq ASC",
        )
        .bind(thread_id.as_str())
        .fetch_all(&self.reader)
        .await?;
        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            let seq: i64 = row.try_get("seq")?;
            let event_json: String = row.try_get("event_json")?;
            events.push(WireEvent {
                seq: seq as u64,
                thread_id: thread_id.clone(),
                event: owned_event(&event_json, thread_id)?,
            });
        }
        Ok(events)
    }

    async fn find_mcp_app(
        &self,
        thread_id: &ThreadId,
        tool_call_id: &str,
    ) -> Result<Option<rein_protocol::McpAppRef>, JournalError> {
        // Only rows that mention an app and this call id are decoded; the
        // decode then checks both exactly.
        let needle = serde_json::to_string(tool_call_id)?;
        let rows = sqlx::query(
            "SELECT event_json FROM daemon_wire_events
             WHERE thread_id = ? AND instr(event_json, '\"mcp_app\"') > 0
               AND instr(event_json, ?) > 0
             ORDER BY seq DESC",
        )
        .bind(thread_id.as_str())
        .bind(needle)
        .fetch_all(&self.reader)
        .await?;
        for row in rows {
            let event_json: String = row.try_get("event_json")?;
            let event = owned_event(&event_json, thread_id)?;
            if let Some(app) = mcp_app_of(event, tool_call_id) {
                return Ok(Some(app));
            }
        }
        Ok(None)
    }

    async fn read_wire_page(
        &self,
        thread_id: &ThreadId,
        after: u64,
        max_events: usize,
        max_bytes: usize,
    ) -> Result<WirePage, JournalError> {
        let rows = self
            .page_rows(thread_id, after, max_events, max_bytes, false)
            .await?;

        let mut more = false;
        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            if row.stopped {
                more = true;
                continue;
            }
            let Some(event_json) = row.event_json else {
                continue;
            };
            events.push(WireEvent {
                seq: row.seq,
                thread_id: thread_id.clone(),
                event: owned_event(&event_json, thread_id)?,
            });
        }
        // A test's append lands where the old two-statement pager would probe
        // for `more`; the page above is already one snapshot and must not
        // change because of it.
        #[cfg(test)]
        if let Some(between) = page_hook::take(self.instance, thread_id) {
            between
                .journal
                .append_wire(&between.thread_id, &between.events)
                .await?;
        }
        self.protect_answers(&mut events).await?;
        Ok(WirePage { events, more })
    }

    async fn read_transcript_page(
        &self,
        thread_id: &ThreadId,
        after: u64,
        max_events: usize,
        max_bytes: usize,
    ) -> Result<TranscriptPage, JournalError> {
        let rows = self
            .page_rows(thread_id, after, max_events, max_bytes, true)
            .await?;
        let mut more = false;
        let mut through = None;
        let mut events = Vec::with_capacity(rows.len());
        for row in rows {
            if row.stopped {
                more = true;
                continue;
            }
            through = Some(row.seq);
            if row.skipped {
                continue;
            }
            let Some(event_json) = row.event_json else {
                continue;
            };
            events.push(WireEvent {
                seq: row.seq,
                thread_id: thread_id.clone(),
                event: owned_event(&event_json, thread_id)?,
            });
        }
        self.protect_answers(&mut events).await?;
        Ok(TranscriptPage {
            events,
            more,
            through,
        })
    }

    async fn read_wire_since_global(&self, after: u64) -> Result<Vec<WireEvent>, JournalError> {
        let rows = sqlx::query(
            "SELECT seq, thread_id, event_json FROM daemon_wire_events
             WHERE seq > ? ORDER BY seq ASC",
        )
        .bind(after as i64)
        .fetch_all(&self.reader)
        .await?;

        let mut events = replay_events(rows)?;
        self.protect_answers(&mut events).await?;
        Ok(events)
    }

    async fn head(&self) -> Result<u64, JournalError> {
        let mut reader = self.reader.acquire().await?;
        read_head(&mut reader).await
    }

    async fn reserve_head(
        &self,
    ) -> Result<futures::future::BoxFuture<'_, Result<u64, JournalError>>, JournalError> {
        // In-memory tests share the writer's sole connection. Never take
        // that connection before the lane, which would invert lock order.
        if self.reader.options().get_max_connections() == 1 {
            return Ok(self.head());
        }
        let mut reader = self.reader.acquire().await?;
        Ok(Box::pin(async move { read_head(&mut reader).await }))
    }

    async fn global_gap(
        &self,
        after: u64,
        through: u64,
        max_events: u64,
        followed: Option<FollowedThreads<'_>>,
    ) -> Result<GlobalGap, JournalError> {
        if let Some(followed) = followed {
            // Every row is read, followed or not, up to one past the scan cap;
            // only the followed ones are counted. A stretch past the scan cap
            // is too long to replay whatever it holds.
            let sql = format!(
                "SELECT COUNT(*) AS scanned,
                        COALESCE(SUM(CASE WHEN followed THEN 1 ELSE 0 END), 0) AS events,
                        COALESCE(SUM(CASE WHEN followed THEN size ELSE 0 END), 0) AS bytes
                   FROM (SELECT octet_length(event_json) AS size,
                                {} AS followed
                           FROM daemon_wire_events LEFT JOIN daemon_event_headers h USING (seq)
                          WHERE seq > ? AND seq <= ?
                          ORDER BY seq ASC
                          LIMIT ?)",
                followed_rows_sql()
            );
            let row = sqlx::query(&sql)
                .bind(followed_json(&followed))
                .bind(after as i64)
                .bind(through as i64)
                .bind(i64::try_from(followed.max_scanned.saturating_add(1)).unwrap_or(i64::MAX))
                .fetch_one(&self.reader)
                .await?;
            let scanned: i64 = row.try_get("scanned")?;
            let events: i64 = row.try_get("events")?;
            let bytes: i64 = row.try_get("bytes")?;
            return Ok(GlobalGap {
                events: events.max(0) as u64,
                bytes: bytes.max(0) as u64,
                cut_short: scanned.max(0) as u64 > followed.max_scanned,
            });
        }
        // The inner LIMIT walks the primary key from `after` and stops one row
        // past the cap, so the scan is bounded whatever the gap.
        let row = sqlx::query(
            "SELECT COUNT(*) AS events, COALESCE(SUM(size), 0) AS bytes
               FROM (SELECT octet_length(event_json) AS size
                       FROM daemon_wire_events
                      WHERE seq > ? AND seq <= ?
                      ORDER BY seq ASC
                      LIMIT ?)",
        )
        .bind(after as i64)
        .bind(through as i64)
        .bind(i64::try_from(max_events.saturating_add(1)).unwrap_or(i64::MAX))
        .fetch_one(&self.reader)
        .await?;
        let events: i64 = row.try_get("events")?;
        let bytes: i64 = row.try_get("bytes")?;
        Ok(GlobalGap {
            events: events.max(0) as u64,
            bytes: bytes.max(0) as u64,
            cut_short: false,
        })
    }

    async fn read_wire_global_page(
        &self,
        after: u64,
        through: u64,
        limit: usize,
        followed: Option<FollowedThreads<'_>>,
    ) -> Result<Vec<WireEvent>, JournalError> {
        let mut after = after;
        loop {
            let rows = match followed {
                None => {
                    sqlx::query(
                        "SELECT seq, thread_id, event_json FROM daemon_wire_events
                      WHERE seq > ? AND seq <= ? ORDER BY seq ASC LIMIT ?",
                    )
                    .bind(after as i64)
                    .bind(through as i64)
                    .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                    .fetch_all(&self.reader)
                    .await?
                }
                Some(followed) => {
                    let sql = format!(
                        "SELECT seq, thread_id, event_json FROM daemon_wire_events LEFT JOIN daemon_event_headers h USING (seq)
                      WHERE seq > ? AND seq <= ? AND {}
                      ORDER BY seq ASC LIMIT ?",
                        followed_rows_sql()
                    );
                    sqlx::query(&sql)
                        .bind(after as i64)
                        .bind(through as i64)
                        .bind(followed_json(&followed))
                        .bind(i64::try_from(limit).unwrap_or(i64::MAX))
                        .fetch_all(&self.reader)
                        .await?
                }
            };
            // A full page can contain only unreadable rows. An empty
            // reply means end of replay to the subscriber, so keep going.
            let Some(last) = rows.last() else {
                return Ok(Vec::new());
            };
            let next = last.try_get::<i64, _>("seq")? as u64;
            let full = rows.len() == limit;
            let mut events = replay_events(rows)?;
            self.protect_answers(&mut events).await?;
            if !events.is_empty() || !full {
                return Ok(events);
            }
            after = next;
        }
    }

    async fn begin_boot(&self, id: &str) -> Result<(), JournalError> {
        self.begin_boot_at(id, Utc::now()).await
    }

    async fn boot_end(&self, id: &str) -> Result<Option<u64>, JournalError> {
        let end: Option<i64> = sqlx::query_scalar(
            "SELECT through_seq FROM daemon_boots WHERE boot_id = ? AND through_seq IS NOT NULL",
        )
        .bind(id)
        .fetch_optional(&self.reader)
        .await?;
        Ok(end.map(|seq| seq as u64))
    }

    async fn journal_id(&self) -> Result<Option<String>, JournalError> {
        // Written once, at open. Every hello reads it, and must not wait
        // while the writer rebuilds the file (ADR-263).
        let id: Option<String> =
            sqlx::query_scalar("SELECT value FROM daemon_journal_meta WHERE key = 'journal_id'")
                .fetch_optional(&self.reader)
                .await?;
        Ok(id)
    }

    async fn guest_resolution_exists(
        &self,
        thread_id: &ThreadId,
        request_id: &str,
    ) -> Result<bool, JournalError> {
        // The partial index on the request id makes this a lookup rather than a
        // walk of the thread's events; the type check keeps an unrelated event
        // that happens to carry the same id string out of the answer.
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM daemon_wire_events
             WHERE thread_id = ?
               AND json_extract(event_json, '$.type') = 'guest_request_resolved'
               AND json_extract(event_json, '$.request_id') = ?
             LIMIT 1",
        )
        .bind(thread_id.as_str())
        .bind(request_id)
        .fetch_optional(&self.reader)
        .await?;
        Ok(found.is_some())
    }

    async fn message_item(
        &self,
        thread_id: &ThreadId,
        item_id: &str,
    ) -> Result<Option<(u64, TurnId)>, JournalError> {
        // The partial expression index on the item id makes this a lookup; the
        // type check keeps any other event that carries an `item` out of it.
        let row = sqlx::query(
            "SELECT seq, json_extract(event_json, '$.turn_id') AS turn_id
             FROM daemon_wire_events
             WHERE json_extract(event_json, '$.type') = 'item_completed'
               AND json_extract(event_json, '$.item.item_id') = ?
               AND thread_id = ?
               AND json_extract(event_json, '$.item.kind') = 'message'
               AND json_extract(event_json, '$.thread_id') = thread_id
             ORDER BY seq
             LIMIT 1",
        )
        .bind(item_id)
        .bind(thread_id.as_str())
        .fetch_optional(&self.reader)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let seq: i64 = row.try_get("seq")?;
        let turn_id: Option<String> = row.try_get("turn_id")?;
        Ok(turn_id.map(|turn_id| (seq as u64, TurnId::new(turn_id))))
    }

    async fn latest_item_completed_at(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Option<DateTime<Utc>>, JournalError> {
        // Newest first along the thread's (thread_id, seq) index: SQLite reads
        // only the event text, never decodes it into Rust, and stops at the
        // first completed item with a source time (usually the last row).
        let at: Option<Option<String>> = sqlx::query_scalar(
            "SELECT json_extract(event_json, '$.at') FROM daemon_wire_events
             WHERE thread_id = ?
               AND json_extract(event_json, '$.type') = 'item_completed'
               AND json_extract(event_json, '$.at') IS NOT NULL
             ORDER BY seq DESC
             LIMIT 1",
        )
        .bind(thread_id.as_str())
        .fetch_optional(&self.reader)
        .await?;
        Ok(at
            .flatten()
            .and_then(|at| serde_json::from_value(serde_json::Value::String(at)).ok()))
    }

    async fn guest_card_exists(
        &self,
        thread_id: &ThreadId,
        request_id: &str,
    ) -> Result<bool, JournalError> {
        let found: Option<i64> = sqlx::query_scalar(
            "SELECT 1 FROM daemon_wire_events
             WHERE thread_id = ?
               AND json_extract(event_json, '$.type') = 'guest_requested'
               AND json_extract(event_json, '$.request.request_id') = ?
             LIMIT 1",
        )
        .bind(thread_id.as_str())
        .bind(request_id)
        .fetch_optional(&self.reader)
        .await?;
        Ok(found.is_some())
    }

    async fn read_domain(&self, thread_id: &ThreadId) -> Result<Vec<ThreadEvent>, JournalError> {
        Ok(self
            .store
            .read_since(thread_id, 0)
            .await?
            .into_iter()
            .map(|stored| stored.event)
            .collect())
    }

    async fn read_lifecycle(
        &self,
        thread_id: &ThreadId,
        created_at: DateTime<Utc>,
    ) -> Result<ThreadState, JournalError> {
        self.lifecycle_state(thread_id, created_at).await
    }

    async fn lifecycle_states_due(&self) -> Result<Vec<ThreadId>, JournalError> {
        self.due_lifecycle_states().await
    }

    async fn store_lifecycle_state(&self, thread_id: &ThreadId) -> Result<(), JournalError> {
        self.save_lifecycle_state(thread_id).await
    }

    async fn read_wire_of_types(
        &self,
        thread_id: &ThreadId,
        types: &[&str],
    ) -> Result<Vec<WireEvent>, JournalError> {
        let mut events = self.wire_rows_of_types(thread_id, types).await?;
        self.protect_answers(&mut events).await?;
        Ok(events)
    }

    async fn newest_turn_started(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Option<(u64, TurnId)>, JournalError> {
        self.last_turn_started(thread_id).await
    }

    async fn removed_turns(&self, thread_id: &ThreadId) -> Result<HashSet<TurnId>, JournalError> {
        self.turns_rewound_away(thread_id).await
    }

    async fn ensure_rewind_index(&self) -> Result<(), JournalError> {
        self.build_rewind_index().await
    }

    async fn read_journaled_turns(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<JournaledTurn>, JournalError> {
        self.read_turns_for(thread_id, TurnRead::All).await
    }

    async fn rewind_cut(
        &self,
        thread_id: &ThreadId,
        item: &str,
    ) -> Result<Option<RewindCut>, JournalError> {
        Ok(self.prompt_history(thread_id, Some(item)).await?.0)
    }

    async fn prompt_was_removed(
        &self,
        thread_id: &ThreadId,
        turn: &TurnId,
    ) -> Result<bool, JournalError> {
        Ok(self.prompt_history(thread_id, None).await?.1.contains(turn))
    }

    async fn read_turns_for(
        &self,
        thread_id: &ThreadId,
        read: TurnRead<'_>,
    ) -> Result<Vec<JournaledTurn>, JournalError> {
        #[cfg(test)]
        if matches!(read, TurnRead::All) {
            self.whole_reads
                .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        }
        let rows = self.turn_rows(thread_id, read).await?;
        let native_rows = sqlx::query(
            "SELECT turn_id, native_turn_id FROM daemon_turn_native_ids WHERE thread_id = ?",
        )
        .bind(thread_id.as_str())
        .fetch_all(&self.reader)
        .await?;
        let steer_items: std::collections::HashSet<String> =
            sqlx::query("SELECT item_id FROM daemon_steer_items WHERE thread_id = ?")
                .bind(thread_id.as_str())
                .fetch_all(&self.reader)
                .await?
                .into_iter()
                .filter_map(|row| row.try_get::<String, _>("item_id").ok())
                .collect();

        let mut turns: Vec<JournaledTurn> = Vec::new();
        let mut positions = HashMap::new();
        let mut running = std::collections::BTreeSet::new();
        let mut prompt_positions = HashMap::new();
        // The turn whose `TurnStarted` has no `TurnCompleted` yet. A queued
        // prompt is journaled under its own turn id while an earlier turn runs,
        // so a row that names only the thread belongs to this turn, not to the
        // newest turn the reader happens to hold.
        let mut open_turn: Option<usize> = None;
        // Prompts an older journal wrote under the running turn instead of the
        // queued turn they belong to, with the sequence they were shown at. Each
        // one is given to the next turn that starts and has no prompt of its
        // own; a turn that already has its own prompt keeps it, and the held
        // prompt never became a turn.
        let mut held_prompts = std::collections::VecDeque::<(u64, JournaledItem)>::new();
        // Set once a held prompt could not be recovered. It is a message the
        // source showed and no turn owns, so every turn from here on is an
        // ambiguous fork point: copying one would drop a row the source had.
        let mut lost_prompt = false;
        // The turns a rewind removed. The cut leaves the transcript for good,
        // and a late row that still names one of them must not put it back: the
        // text the person edited away may be a secret.
        let mut removed_turns: HashSet<TurnId> = HashSet::new();
        // The item each streaming assistant reply is filling, by item id. A
        // reply that never finished stays here and is rebuilt from its deltas
        // once every event has been read.
        let mut streaming: std::collections::HashMap<String, (usize, usize)> =
            std::collections::HashMap::new();
        for row in rows {
            let seq: i64 = row.try_get("seq")?;
            let seq = u64::try_from(seq).unwrap_or(0);
            let Some(event_json) = row.try_get::<Option<String>, _>("event_json")? else {
                // A detail outside the prefix can be the first row naming
                // a turn. It still establishes order and copied history.
                let turn_id = TurnId::new(row.try_get::<String, _>("turn_id")?);
                if !removed_turns.contains(&turn_id) {
                    let index = turn_index(&mut positions, &mut turns, &turn_id);
                    turns[index].copied |= row.try_get::<bool, _>("copied")?;
                }
                continue;
            };
            let recorded_at: String = row.try_get("recorded_at")?;
            let recorded_at = DateTime::parse_from_rfc3339(&recorded_at)
                .map(|value| value.with_timezone(&Utc))
                .unwrap_or_else(|_| Utc::now());
            let event = owned_event(&event_json, thread_id)?;
            match event {
                Event::TurnStarted {
                    turn_id,
                    started_at,
                    ..
                } => {
                    if removed_turns.contains(&turn_id) {
                        continue;
                    }
                    let previous_open = open_turn;
                    let index = turn_index(&mut positions, &mut turns, &turn_id);
                    if turns[index].status.is_none() {
                        running.insert(index);
                    }
                    turns[index].started_at = Some(started_at);
                    turns[index].started_seq = Some(seq);
                    // An older journal wrote a queued prompt under the turn it
                    // waited behind. The next turn that starts is the one it
                    // was waiting to become, so hand it the oldest such prompt —
                    // but only when this turn has no prompt of its own. A turn
                    // that already sent one is a later message, and attaching
                    // the held prompt to it would put a message it never sent
                    // into its transcript.
                    if previous_open != Some(index) && !held_prompts.is_empty() {
                        let has_own_prompt = turns[index].items.iter().any(is_user_prompt);
                        if has_own_prompt {
                            lost_prompt = true;
                        } else {
                            let (prompt_seq, prompt) =
                                held_prompts.pop_front().expect("held prompt");
                            if let JournaledItem::Item {
                                item: Item::Message { item_id, .. },
                                ..
                            } = &prompt
                            {
                                prompt_positions
                                    .entry(item_id.clone())
                                    .or_insert((index, prompt_seq));
                            }
                            turns[index].insert_item(0, prompt_seq, prompt);
                        }
                    }
                    if lost_prompt {
                        turns[index].lost_prompt = true;
                    }
                    open_turn = Some(index);
                }
                Event::ItemCompleted {
                    item, turn_id, at, ..
                } => {
                    if removed_turns.contains(&turn_id) {
                        continue;
                    }
                    let index = turn_index(&mut positions, &mut turns, &turn_id);
                    // An explicit authoring time marks a copied record: a live
                    // turn's items carry none and fall back to the journal's.
                    if at.is_some() {
                        turns[index].copied = true;
                    }
                    let at = at.unwrap_or(recorded_at);
                    // A user item that arrives while its turn is already open,
                    // after that turn's own prompt, is a prompt an older journal
                    // stored under the turn it was queued behind. It belongs to
                    // the next turn that starts, never to this one. A steer is
                    // the exception: it was written into this running turn on
                    // purpose, and the journal marked its row as one (ADR-047).
                    let steered = matches!(
                        &item,
                        Item::Message { item_id, .. } if steer_items.contains(item_id)
                    );
                    if steered && let Item::Message { item_id, .. } = &item {
                        turns[index].steers.push(item_id.clone());
                    }
                    if is_user_message(&item)
                        && !steered
                        && open_turn == Some(index)
                        && turns[index].items.iter().any(is_user_prompt)
                    {
                        held_prompts.push_back((seq, JournaledItem::Item { item, at }));
                        continue;
                    }
                    // The daemon finishes a streamed reply with one item that
                    // carries the same id as its deltas. Keep the one entry the
                    // reader already saw, so the fork shows the reply once.
                    if let Item::Message { item_id, .. } = &item
                        && let Some((turn, position)) = streaming.remove(item_id)
                        && let JournaledItem::Item {
                            item:
                                Item::Message {
                                    text, attachments, ..
                                },
                            at: streamed_at,
                        } = &mut turns[turn].items[position]
                    {
                        if let Item::Message {
                            text: complete_text,
                            attachments: complete_attachments,
                            ..
                        } = item
                        {
                            // The completion is authoritative about the text;
                            // the delta time stays the message's own.
                            *text = complete_text;
                            *attachments = complete_attachments;
                        }
                        if at > *streamed_at {
                            *streamed_at = at;
                        }
                        continue;
                    }
                    if let Item::Message {
                        item_id,
                        role: rein_protocol::MessageRole::User,
                        ..
                    } = &item
                    {
                        prompt_positions
                            .entry(item_id.clone())
                            .or_insert((index, seq));
                    }
                    turns[index].push_item(seq, JournaledItem::Item { item, at });
                }
                Event::MessageDelta {
                    turn_id,
                    item_id,
                    text,
                    ..
                } => {
                    if removed_turns.contains(&turn_id) {
                        continue;
                    }
                    let index = turn_index(&mut positions, &mut turns, &turn_id);
                    if let Some((turn, position)) = streaming.get(&item_id) {
                        if let JournaledItem::Item {
                            item: Item::Message { text: current, .. },
                            ..
                        } = &mut turns[*turn].items[*position]
                        {
                            current.push_str(&text);
                        }
                    } else {
                        let position = turns[index].items.len();
                        turns[index].push_item(
                            seq,
                            JournaledItem::Item {
                                item: Item::Message {
                                    item_id: item_id.clone(),
                                    role: rein_protocol::MessageRole::Assistant,
                                    text,
                                    attachments: Vec::new(),
                                },
                                at: recorded_at,
                            },
                        );
                        streaming.insert(item_id, (index, position));
                    }
                }
                Event::ToolCall {
                    turn_id, tool_call, ..
                } => {
                    if removed_turns.contains(&turn_id) {
                        continue;
                    }
                    let index = turn_index(&mut positions, &mut turns, &turn_id);
                    turns[index].push_item(seq, JournaledItem::ToolCall { tool_call });
                }
                Event::Plan {
                    turn_id, entries, ..
                } => {
                    if removed_turns.contains(&turn_id) {
                        continue;
                    }
                    let index = turn_index(&mut positions, &mut turns, &turn_id);
                    match turns[index]
                        .items
                        .iter_mut()
                        .find(|item| matches!(item, JournaledItem::Plan { .. }))
                    {
                        // A plan replaces the whole list, so only the last one
                        // is part of what the transcript shows.
                        Some(JournaledItem::Plan {
                            entries: current, ..
                        }) => *current = entries,
                        _ => turns[index].push_item(seq, JournaledItem::Plan { entries }),
                    }
                }
                // These name a thread but not a turn: the stream attaches them
                // to the turn that was running, so the reader does the same.
                // The open turn is the one whose start has no end yet; falling
                // back to the newest turn only when nothing is open keeps a
                // queued prompt's turn from taking an earlier turn's row.
                Event::SystemNotice { message, .. } => {
                    if let Some(turn) = attach_turn(&mut turns, open_turn) {
                        turn.push_item(
                            seq,
                            JournaledItem::SystemNotice {
                                message,
                                at: recorded_at,
                            },
                        );
                    }
                }
                Event::Error {
                    message,
                    hint,
                    retryable,
                    ..
                } => {
                    if let Some(turn) = attach_turn(&mut turns, open_turn) {
                        turn.push_item(
                            seq,
                            JournaledItem::Error {
                                message,
                                hint,
                                retryable,
                                at: recorded_at,
                            },
                        );
                    }
                }
                Event::UsageLimitHit {
                    reset_at,
                    auto_resume,
                    ..
                } => {
                    if let Some(turn) = attach_turn(&mut turns, open_turn) {
                        turn.push_item(
                            seq,
                            JournaledItem::Limit {
                                reset_at,
                                auto_resume,
                                at: recorded_at,
                            },
                        );
                    }
                }
                Event::SubagentSpawned { subagent, .. }
                | Event::SubagentUpdated { subagent, .. }
                | Event::SubagentFinished { subagent, .. } => {
                    fold_subagent(&mut turns, &subagent);
                }
                Event::TurnCompleted {
                    turn_id,
                    status,
                    usage,
                    changes,
                    ..
                } => {
                    if removed_turns.contains(&turn_id) {
                        continue;
                    }
                    let index = turn_index(&mut positions, &mut turns, &turn_id);
                    turns[index].status = Some(status);
                    turns[index].usage = Some(usage);
                    turns[index].changes = changes;
                    turns[index].completed_seq = Some(seq);
                    running.remove(&index);
                    if open_turn == Some(index) {
                        open_turn = running.last().copied();
                    }
                }
                Event::ThreadRewound { before_item_id, .. } => {
                    // The same cut `rewind::live_prompts` makes: the named
                    // prompt and everything after it left the conversation. A
                    // fork must never copy them back, so they leave this reader
                    // too, and any later row that still names one is ignored.
                    let Some(&(cut, cut_seq)) = prompt_positions.get(&before_item_id) else {
                        continue;
                    };
                    drop(running.split_off(&cut));
                    for turn in turns.drain(cut..) {
                        positions.remove(&turn.turn_id);
                        for item in turn.items {
                            if let JournaledItem::Item {
                                item:
                                    Item::Message {
                                        item_id,
                                        role: rein_protocol::MessageRole::User,
                                        ..
                                    },
                                ..
                            } = item
                                && prompt_positions
                                    .get(&item_id)
                                    .is_some_and(|(index, _)| *index >= cut)
                            {
                                prompt_positions.remove(&item_id);
                            }
                        }
                        removed_turns.insert(turn.turn_id);
                    }
                    // A prompt an older journal held without a turn of its own
                    // stays held when it was shown before the cut item, and
                    // leaves with the cut when it was shown after it.
                    held_prompts.retain(|(seq, _)| *seq < cut_seq);
                    // Streamed text still refers to turn indexes the cut dropped.
                    streaming.retain(|_, (turn, _)| *turn < cut);
                    open_turn = running.last().copied();
                }
                _ => {}
            }
        }

        // A reply that was still streaming when the daemon stopped exists only
        // as deltas. The person saw it, so its rebuilt text belongs in the
        // copied transcript; only a reply that never produced a character is
        // dropped.
        let mut empty: Vec<(usize, usize)> = streaming
            .into_values()
            .filter(|(turn, position)| {
                matches!(
                    &turns[*turn].items[*position],
                    JournaledItem::Item {
                        item: Item::Message { text, .. },
                        ..
                    } if text.is_empty()
                )
            })
            .collect();
        empty.sort_unstable_by(|left, right| right.cmp(left));
        for (turn, position) in empty {
            turns[turn].remove_item(position);
        }

        let mut native: std::collections::HashMap<String, String> =
            std::collections::HashMap::new();
        for row in native_rows {
            let turn_id: String = row.try_get("turn_id")?;
            let native_turn_id: String = row.try_get("native_turn_id")?;
            native.insert(turn_id, native_turn_id);
        }
        for turn in &mut turns {
            turn.native_turn_id = native.get(turn.turn_id.as_str()).cloned();
        }

        // A daemon from before this round recorded a host loss as the domain
        // event and an error row, but never the wire `TurnCompleted` that now
        // ends the turn it lost. Without that row the turn reads as "started,
        // never settled", which refuses a fork at it and at every later turn
        // forever. The domain log still holds the evidence: a turn that had
        // already started when a host loss was recorded, and which never
        // reported its own end, ended with that loss. It is settled as
        // interrupted here, exactly as a restart records it now. The domain
        // log is asked only when such a turn is there.
        if turns
            .iter()
            .any(|turn| turn.status.is_none() && turn.started_at.is_some())
        {
            let host_lost = self.host_losses(thread_id).await?;
            for turn in &mut turns {
                if turn.status.is_some() {
                    continue;
                }
                let Some(started) = turn.started_at else {
                    continue;
                };
                if host_lost.iter().any(|at| *at >= started) {
                    turn.status = Some(rein_protocol::TurnStatus::Interrupted);
                }
            }
        }
        Ok(turns)
    }

    async fn note_native_turn(
        &self,
        thread_id: &ThreadId,
        turn_id: &rein_protocol::TurnId,
        native_turn_id: &str,
    ) -> Result<(), JournalError> {
        sqlx::query(
            "INSERT INTO daemon_turn_native_ids (thread_id, turn_id, native_turn_id)
             VALUES (?, ?, ?)
             ON CONFLICT(thread_id, turn_id) DO NOTHING",
        )
        .bind(thread_id.as_str())
        .bind(turn_id.as_str())
        .bind(native_turn_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }
    async fn clear_handoff_pending(
        &self,
        thread_id: &ThreadId,
        switch_generation: u64,
    ) -> Result<bool, JournalError> {
        // The row changes behind the cache: the next write is a full one.
        let mut written = self.written.lock().await;
        written.remove(thread_id);
        let result = sqlx::query(
            "UPDATE daemon_threads SET handoff_pending = 0
             WHERE thread_id = ? AND switch_generation = ?",
        )
        .bind(thread_id.as_str())
        .bind(switch_generation as i64)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn fall_back_from_native_resume(
        &self,
        thread_id: &ThreadId,
        switch_generation: u64,
        rewind_fallback: bool,
    ) -> Result<bool, JournalError> {
        // In one statement the resume id this fallback could not use is
        // cleared, the history is owed, and the import's one native resume is
        // spent. A fallback that replaces a refused native rewind also records
        // that the next session starts from a handoff. The generation guard
        // means a fallback that lost its thread to a later switch changes
        // nothing at all.
        let rewind_json = rewind_fallback
            .then(|| serde_json::to_string(&rein_protocol::PendingRewind::Handoff))
            .transpose()?;
        // The row changes behind the cache: the next write is a full one.
        let mut written = self.written.lock().await;
        written.remove(thread_id);
        let result = sqlx::query(
            "UPDATE daemon_threads
                SET resume_id = NULL,
                    agent_fingerprint = NULL,
                    handoff_pending = 1,
                    rewind_json = COALESCE(?, rewind_json),
                    imported_json = CASE
                        WHEN json_valid(imported_json)
                            THEN json_set(imported_json, '$.native_resume', json('false'))
                        ELSE imported_json
                    END,
                    forked_json = CASE
                        WHEN json_valid(forked_json)
                            THEN json_set(forked_json, '$.native_fork', json('false'))
                        ELSE forked_json
                    END
              WHERE thread_id = ? AND switch_generation = ?",
        )
        .bind(rewind_json.as_deref())
        .bind(thread_id.as_str())
        .bind(switch_generation as i64)
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    async fn mark_item_accepted(
        &self,
        thread_id: &ThreadId,
        item_id: &str,
    ) -> Result<(), JournalError> {
        sqlx::query("DELETE FROM daemon_pending_items WHERE thread_id = ? AND item_id = ?")
            .bind(thread_id.as_str())
            .bind(item_id)
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    async fn pending_item_ids(&self, thread_id: &ThreadId) -> Result<Vec<String>, JournalError> {
        let rows = sqlx::query(
            "SELECT item_id FROM daemon_pending_items WHERE thread_id = ? ORDER BY rowid ASC",
        )
        .bind(thread_id.as_str())
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter()
            .map(|row| {
                row.try_get::<String, _>("item_id")
                    .map_err(JournalError::from)
            })
            .collect()
    }

    async fn upsert_pr_link(&self, link: &PrLinkRecord) -> Result<(), JournalError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "INSERT INTO daemon_pr_links
                (thread_id, account_id, forge, base_url, owner, repo, number, linked_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(thread_id, forge, base_url, owner, repo, number) DO UPDATE SET
                account_id = excluded.account_id",
        )
        .bind(link.thread_id.as_str())
        .bind(&link.account_id)
        .bind(link.repo.forge.slug())
        .bind(&link.repo.base_url)
        .bind(&link.repo.owner)
        .bind(&link.repo.repo)
        .bind(i64::from(link.number))
        .bind(link.linked_at.to_rfc3339())
        .execute(&mut *transaction)
        .await?;
        // The old grant and any queued final belong to that account,
        // even if the daemon stops immediately after committing this link.
        sqlx::query(
            "DELETE FROM daemon_pr_watches WHERE thread_id=? AND forge=? AND base_url=?
             AND owner=? AND repo=? AND number=? AND account_id<>?",
        )
        .bind(link.thread_id.as_str())
        .bind(link.repo.forge.slug())
        .bind(&link.repo.base_url)
        .bind(&link.repo.owner)
        .bind(&link.repo.repo)
        .bind(i64::from(link.number))
        .bind(&link.account_id)
        .execute(&mut *transaction)
        .await?;
        sqlx::query(
            "DELETE FROM daemon_pr_finals WHERE thread_id=? AND pr_key=?
             AND CASE WHEN json_valid(payload) THEN json_extract(payload,'$.account_id') END <> ?",
        )
        .bind(link.thread_id.as_str())
        .bind(final_key(&link.repo, link.number)?)
        .bind(&link.account_id)
        .execute(&mut *transaction)
        .await?;
        transaction.commit().await?;
        Ok(())
    }

    async fn remove_pr_link(
        &self,
        thread_id: &ThreadId,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<(), JournalError> {
        sqlx::query(
            "DELETE FROM daemon_pr_links
             WHERE thread_id = ? AND forge = ? AND base_url = ? AND owner = ? AND repo = ?
               AND number = ?",
        )
        .bind(thread_id.as_str())
        .bind(repo.forge.slug())
        .bind(&repo.base_url)
        .bind(&repo.owner)
        .bind(&repo.repo)
        .bind(i64::from(number))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn set_pr_link_outcome(
        &self,
        thread_id: &ThreadId,
        repo: &ForgeRepoRef,
        number: u32,
        outcome: Option<&PrLinkOutcome>,
    ) -> Result<(), JournalError> {
        let state = outcome.map(|outcome| match outcome.state {
            PrLinkEnd::Merged => "merged",
            PrLinkEnd::Closed => "closed",
        });
        let time = |value: Option<DateTime<Utc>>| value.map(|value| value.to_rfc3339());
        sqlx::query(
            "UPDATE daemon_pr_links
             SET state = ?, merged_at = ?, closed_at = ?, checked_at = ?
             WHERE thread_id = ? AND forge = ? AND base_url = ? AND owner = ? AND repo = ?
               AND number = ?",
        )
        .bind(state)
        .bind(time(outcome.and_then(|outcome| outcome.merged_at)))
        .bind(time(outcome.and_then(|outcome| outcome.closed_at)))
        .bind(time(outcome.map(|outcome| outcome.checked_at)))
        .bind(thread_id.as_str())
        .bind(repo.forge.slug())
        .bind(&repo.base_url)
        .bind(&repo.owner)
        .bind(&repo.repo)
        .bind(i64::from(number))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn pr_links_for_thread(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<PrLinkRecord>, JournalError> {
        let rows = sqlx::query(
            "SELECT thread_id, account_id, forge, base_url, owner, repo, number, linked_at,
                    state, merged_at, closed_at, checked_at
             FROM daemon_pr_links WHERE thread_id = ?
             ORDER BY linked_at ASC, rowid ASC",
        )
        .bind(thread_id.as_str())
        .fetch_all(&self.reader)
        .await?;
        rows.into_iter().map(pr_link_from_row).collect()
    }

    async fn pr_links_for_pr(
        &self,
        repo: &ForgeRepoRef,
        number: u32,
    ) -> Result<Vec<PrLinkRecord>, JournalError> {
        let rows = sqlx::query(
            "SELECT thread_id, account_id, forge, base_url, owner, repo, number, linked_at,
                    state, merged_at, closed_at, checked_at
             FROM daemon_pr_links
             WHERE forge = ? AND base_url = ? AND owner = ? AND repo = ? AND number = ?
             ORDER BY linked_at ASC, rowid ASC",
        )
        .bind(repo.forge.slug())
        .bind(&repo.base_url)
        .bind(&repo.owner)
        .bind(&repo.repo)
        .bind(i64::from(number))
        .fetch_all(&self.reader)
        .await?;
        rows.into_iter().map(pr_link_from_row).collect()
    }

    async fn all_pr_links(&self) -> Result<Vec<PrLinkRecord>, JournalError> {
        let rows = sqlx::query(
            "SELECT thread_id, account_id, forge, base_url, owner, repo, number, linked_at,
                    state, merged_at, closed_at, checked_at
             FROM daemon_pr_links
             ORDER BY linked_at DESC, rowid DESC",
        )
        .fetch_all(&self.reader)
        .await?;
        rows.into_iter().map(pr_link_from_row).collect()
    }

    async fn messages_before(
        &self,
        before: Option<u64>,
        limit: u32,
        scope: Option<&HashSet<ThreadId>>,
    ) -> Result<Vec<JournaledMessage>, JournalError> {
        // The two `json_extract` terms repeat the partial index's condition,
        // which is what lets SQLite walk `idx_daemon_wire_events_messages`.
        // Apply the caller's scope before LIMIT so a hidden thread can
        // neither fill a page nor supply the continuation cursor.
        let scope = scope.map(serde_json::to_string).transpose()?;
        let rows = sqlx::query(
            "SELECT seq, thread_id,
                    json_extract(event_json, '$.turn_id') AS turn_id,
                    json_extract(event_json, '$.item.role') AS role,
                    json_extract(event_json, '$.item.item_id') AS item_id,
                    json_extract(event_json, '$.item.text') AS text
             FROM daemon_wire_events
             WHERE json_valid(event_json)
               AND json_extract(event_json, '$.type') = 'item_completed'
               AND json_extract(event_json, '$.item.kind') = 'message'
               AND seq < ?
               AND (? IS NULL OR thread_id IN (SELECT value FROM json_each(?)))
               AND json_extract(event_json, '$.thread_id') = thread_id
             ORDER BY seq DESC
             LIMIT ?",
        )
        .bind(before.map_or(i64::MAX, |before| before.min(i64::MAX as u64) as i64))
        .bind(&scope)
        .bind(&scope)
        .bind(i64::from(limit))
        .fetch_all(&self.reader)
        .await?;
        let mut messages = Vec::with_capacity(rows.len());
        for row in rows {
            let seq: i64 = row.try_get("seq")?;
            let thread_id: String = row.try_get("thread_id")?;
            let turn_id: Option<String> = row.try_get("turn_id")?;
            let role: Option<String> = row.try_get("role")?;
            let text: Option<String> = row.try_get("text")?;
            let role = match role.as_deref() {
                Some("user") => rein_protocol::MessageRole::User,
                Some("assistant") => rein_protocol::MessageRole::Assistant,
                Some("system") => rein_protocol::MessageRole::System,
                _ => continue,
            };
            messages.push(JournaledMessage {
                item_id: row.try_get("item_id")?,
                seq: seq as u64,
                thread_id: ThreadId::new(thread_id),
                turn_id: TurnId::new(turn_id.unwrap_or_default()),
                role,
                text: text.unwrap_or_default(),
            });
        }
        Ok(messages)
    }

    async fn save_pr_watches(
        &self,
        watches: &[StoredPrWatch],
        removed: Option<(&ThreadId, Option<(&ForgeRepoRef, u32)>)>,
    ) -> Result<(), JournalError> {
        let mut transaction = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if let Some((thread, pr)) = removed {
            if let Some((repo, number)) = pr {
                sqlx::query("DELETE FROM daemon_pr_watches WHERE thread_id=? AND forge=? AND base_url=? AND owner=? AND repo=? AND number=?")
                   .bind(thread.as_str()).bind(repo.forge.slug()).bind(&repo.base_url).bind(&repo.owner).bind(&repo.repo).bind(i64::from(number))
                   .execute(&mut *transaction).await?;
            } else {
                sqlx::query("DELETE FROM daemon_pr_watches WHERE thread_id=?")
                    .bind(thread.as_str())
                    .execute(&mut *transaction)
                    .await?;
            }
            let key = pr
                .map(|(repo, number)| final_key(repo, number))
                .transpose()?;
            sqlx::query(
                "DELETE FROM daemon_pr_finals WHERE thread_id=? AND (? IS NULL OR pr_key=?)",
            )
            .bind(thread.as_str())
            .bind(&key)
            .bind(&key)
            .execute(&mut *transaction)
            .await?;
        }
        // Unreadable rows are not represented in a snapshot. Leave them
        // byte-for-byte intact, including the grant, on every replacement.
        let mut keep = Vec::new();
        for row in sqlx::query(
            "SELECT rowid, thread_id, account_id, forge, base_url, owner, repo, number,
                    client_id, family, ceiling, watched_at, told
             FROM daemon_pr_watches",
        )
        .fetch_all(&mut *transaction)
        .await?
        {
            let id: i64 = row.try_get("rowid")?;
            if pr_watch_from_row(row).is_err() {
                keep.push(id);
            }
        }
        sqlx::query(
            "DELETE FROM daemon_pr_watches WHERE rowid NOT IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(&keep)?)
        .execute(&mut *transaction)
        .await?;
        // An older snapshot can have been taken while a send was in flight.
        // A committed receipt always wins over that snapshot. Keep the
        // receipt until no snapshot can still contain the pending ticket.
        let accepted: std::collections::HashSet<String> =
            sqlx::query_scalar::<_, String>("SELECT ticket FROM daemon_pr_receipts")
                .fetch_all(&mut *transaction)
                .await?
                .into_iter()
                .collect();
        let pending: Vec<_> = watches
            .iter()
            .filter_map(|w| w.dispatch.as_ref().map(|(ticket, _)| ticket))
            .collect();
        sqlx::query(
            "DELETE FROM daemon_pr_receipts WHERE ticket NOT IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(&pending)?)
        .execute(&mut *transaction)
        .await?;
        keep.clear();
        for row in sqlx::query("SELECT rowid,thread_id,pr_key,payload FROM daemon_pr_finals")
            .fetch_all(&mut *transaction)
            .await?
        {
            if final_watch(&row).is_none() {
                keep.push(row.try_get("rowid")?);
            }
        }
        sqlx::query(
            "DELETE FROM daemon_pr_finals WHERE rowid NOT IN (SELECT value FROM json_each(?))",
        )
        .bind(serde_json::to_string(&keep)?)
        .execute(&mut *transaction)
        .await?;
        for watch in watches {
            if watch.told.as_deref() == Some(crate::pr_links::FINAL_NOTICE) {
                save_final_on(&mut transaction, watch.clone()).await?;
                continue;
            }
            let mut told = watch.told.as_deref();
            let mut dispatch = None;
            let mut after = None;
            if let Some((ticket, cursor)) = &watch.dispatch {
                if accepted.contains(ticket) {
                    let Some(cursor) = cursor else {
                        save_final_on(&mut transaction, watch.clone()).await?;
                        continue;
                    };
                    told = Some(cursor.as_str());
                } else {
                    dispatch = Some(ticket.as_str());
                    after = cursor.as_deref();
                }
            }
            let ceiling = match watch.grant.as_ref().and_then(|grant| grant.ceiling) {
                Some(ceiling) => Some(serde_json::to_string(&ceiling).map_err(|error| {
                    JournalError::Database(sqlx::Error::Protocol(error.to_string()))
                })?),
                None => None,
            };
            sqlx::query(
                "INSERT INTO daemon_pr_watches
                    (thread_id, account_id, forge, base_url, owner, repo, number,
                     client_id, family, ceiling, watched_at, told, dispatch, after_told)
                 VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
            )
            .bind(watch.thread_id.as_str())
            .bind(&watch.account_id)
            .bind(watch.repo.forge.slug())
            .bind(&watch.repo.base_url)
            .bind(&watch.repo.owner)
            .bind(&watch.repo.repo)
            .bind(i64::from(watch.number))
            .bind(watch.grant.as_ref().map(|grant| grant.client_id.as_str()))
            .bind(watch.grant.as_ref().map(|grant| grant.family.as_str()))
            .bind(ceiling)
            .bind(watch.watched_at.to_rfc3339())
            .bind(told)
            .bind(dispatch)
            .bind(after)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    async fn pr_watches(&self) -> Result<Vec<StoredPrWatch>, JournalError> {
        let mut read = self.reader.begin().await?;
        let rows = sqlx::query(
            "SELECT thread_id, account_id, forge, base_url, owner, repo, number,
                    client_id, family, ceiling, watched_at, told
             FROM daemon_pr_watches w WHERE EXISTS (
                SELECT 1 FROM daemon_pr_links l WHERE l.thread_id=w.thread_id
                AND l.forge=w.forge AND l.base_url=w.base_url AND l.owner=w.owner
                AND l.repo=w.repo AND l.number=w.number AND l.account_id=w.account_id
             ) ORDER BY watched_at ASC, rowid ASC",
        )
        .fetch_all(&mut *read)
        .await?;
        let mut watches: Vec<_> = rows
            .into_iter()
            .filter_map(|row| match pr_watch_from_row(row) {
                Ok(watch) => Some(watch),
                Err(error) => {
                    tracing::warn!(%error,"keeping an unreadable PR watch offline");
                    None
                }
            })
            .collect();
        for row in sqlx::query("SELECT thread_id,pr_key,payload FROM daemon_pr_finals")
            .fetch_all(&mut *read)
            .await?
        {
            if let Some(watch) = final_watch(&row) {
                // Older versions could commit the link and crash before
                // saving the new registry. Check the same snapshot as above.
                let linked: bool = sqlx::query_scalar(
                    "SELECT EXISTS(SELECT 1 FROM daemon_pr_links WHERE thread_id=?
                     AND forge=? AND base_url=? AND owner=? AND repo=? AND number=? AND account_id=?)",
                )
                .bind(watch.thread_id.as_str())
                .bind(watch.repo.forge.slug())
                .bind(&watch.repo.base_url)
                .bind(&watch.repo.owner)
                .bind(&watch.repo.repo)
                .bind(i64::from(watch.number))
                .bind(&watch.account_id)
                .fetch_one(&mut *read)
                .await?;
                if linked {
                    watches.push(watch);
                }
            } else {
                tracing::warn!("keeping an unreadable final PR notice offline");
            }
        }
        read.commit().await?;
        Ok(watches)
    }

    async fn upsert_issue_link(&self, link: &IssueLinkRecord) -> Result<(), JournalError> {
        let (kind, key) = issue_scope_parts(&link.scope);
        let scope_json = serde_json::to_string(&link.scope)
            .map_err(|error| JournalError::Database(sqlx::Error::Protocol(error.to_string())))?;
        sqlx::query(
            "INSERT INTO daemon_issue_links
                (thread_id, account_id, scope_kind, scope_key, scope_json, issue_id,
                 identifier, title, linked_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(thread_id, scope_kind, scope_key, issue_id) DO UPDATE SET
                account_id = excluded.account_id,
                identifier = excluded.identifier,
                title = excluded.title",
        )
        .bind(link.thread_id.as_str())
        .bind(&link.account_id)
        .bind(kind)
        .bind(key)
        .bind(scope_json)
        .bind(&link.issue_id)
        .bind(&link.identifier)
        .bind(&link.title)
        .bind(link.linked_at.to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn remove_issue_link(
        &self,
        thread_id: &ThreadId,
        scope: &rein_protocol::IssueScope,
        issue_id: &str,
    ) -> Result<(), JournalError> {
        let (kind, key) = issue_scope_parts(scope);
        sqlx::query(
            "DELETE FROM daemon_issue_links
             WHERE thread_id = ? AND scope_kind = ? AND scope_key = ? AND issue_id = ?",
        )
        .bind(thread_id.as_str())
        .bind(kind)
        .bind(key)
        .bind(issue_id)
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn issue_links_for_thread(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<IssueLinkRecord>, JournalError> {
        let rows = sqlx::query(
            "SELECT thread_id, account_id, scope_json, issue_id, identifier, title, linked_at
             FROM daemon_issue_links WHERE thread_id = ?
             ORDER BY linked_at ASC, rowid ASC",
        )
        .bind(thread_id.as_str())
        .fetch_all(&self.reader)
        .await?;
        rows.into_iter().map(issue_link_from_row).collect()
    }

    async fn list_schedules(&self) -> Result<Vec<ScheduleTask>, JournalError> {
        let rows = sqlx::query(
            "SELECT task_id, name, host, workspace_path, harness, agent_id, model,
                    runtime_mode, prompt, schedule_json, timezone, destination, enabled,
                    thread_id, webhook_secret, once_consumed, once_slot, next_run_at, created_at, updated_at,
                    tuning_json, webhook_filters
             FROM daemon_schedules ORDER BY created_at ASC, rowid ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut tasks = Vec::with_capacity(rows.len());
        for row in rows {
            let mut task = schedule_task_from_row(row)?;
            task.last_run = self.schedule_runs(&task.task_id, 1).await?.pop();
            tasks.push(task);
        }
        Ok(tasks)
    }

    async fn schedule(
        &self,
        task_id: &ScheduleTaskId,
    ) -> Result<Option<ScheduleTask>, JournalError> {
        let row = sqlx::query(
            "SELECT task_id, name, host, workspace_path, harness, agent_id, model,
                    runtime_mode, prompt, schedule_json, timezone, destination, enabled,
                    thread_id, webhook_secret, once_consumed, once_slot, next_run_at, created_at, updated_at,
                    tuning_json, webhook_filters
             FROM daemon_schedules WHERE task_id = ?",
        )
        .bind(task_id.as_str())
        .fetch_optional(&self.pool)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let mut task = schedule_task_from_row(row)?;
        task.last_run = self.schedule_runs(task_id, 1).await?.pop();
        Ok(Some(task))
    }

    async fn upsert_schedule(&self, task: &ScheduleTask) -> Result<(), JournalError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("UPDATE daemon_schedules SET launch_state='cancelled' WHERE task_id=? AND launch_state='admitted' AND launch_receipt IS NULL").bind(task.task_id.as_str()).execute(&mut *tx).await?;
        upsert_schedule_row(&mut tx, task).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn delete_schedule(&self, task_id: &ScheduleTaskId) -> Result<bool, JournalError> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM daemon_schedule_runs WHERE task_id = ?")
            .bind(task_id.as_str())
            .execute(&mut *tx)
            .await?;
        let deleted = sqlx::query("DELETE FROM daemon_schedules WHERE task_id = ?")
            .bind(task_id.as_str())
            .execute(&mut *tx)
            .await?
            .rows_affected()
            > 0;
        tx.commit().await?;
        Ok(deleted)
    }

    async fn append_schedule_run(
        &self,
        run: &mut ScheduleRun,
        keep: usize,
    ) -> Result<(), JournalError> {
        let mut tx = self.pool.begin().await?;
        insert_schedule_run(&mut tx, run).await?;
        trim_schedule_runs(&mut tx, &run.task_id, keep).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn commit_schedule_run(
        &self,
        run: &mut ScheduleRun,
        task: &ScheduleTask,
        keep: usize,
        launch: Option<&str>,
    ) -> Result<(), JournalError> {
        let mut tx = self.pool.begin().await?;
        if let Some(launch) = launch {
            let retired=sqlx::query("UPDATE daemon_schedules SET launch=NULL,launch_json=NULL,launch_state=NULL,launch_receipt=NULL WHERE task_id=? AND launch=? AND (launch_receipt IS NOT NULL)=?
                AND ((launch_state='accepted' AND launch_receipt IS NOT NULL)
                  OR (launch_state IN ('admitted','cancelled') AND launch_receipt IS NULL))")
                .bind(task.task_id.as_str()).bind(launch).bind(run.outcome==ScheduleRunOutcome::Started).execute(&mut *tx).await?;
            if retired.rows_affected() != 1 {
                return Err(JournalError::Migration(
                    "The scheduled launch receipt changed.".into(),
                ));
            }
        }
        insert_schedule_run(&mut tx, run).await?;
        trim_schedule_runs(&mut tx, &run.task_id, keep).await?;
        upsert_schedule_row(&mut tx, task).await?;
        tx.commit().await?;
        Ok(())
    }

    async fn schedule_runs(
        &self,
        task_id: &ScheduleTaskId,
        limit: usize,
    ) -> Result<Vec<ScheduleRun>, JournalError> {
        let limit = i64::try_from(limit.max(1)).unwrap_or(i64::MAX);
        let rows = sqlx::query(
            "SELECT run_id, task_id, scheduled_for, started_at, thread_id, outcome, detail
             FROM daemon_schedule_runs WHERE task_id = ?
             ORDER BY run_id DESC LIMIT ?",
        )
        .bind(task_id.as_str())
        .bind(limit)
        .fetch_all(&self.pool)
        .await?;
        rows.into_iter().map(schedule_run_from_row).collect()
    }

    async fn mark_secret_family(&self, family: &ThreadId) -> Result<(), JournalError> {
        sqlx::query(
            "INSERT OR IGNORE INTO daemon_secret_families (family, marked_at) VALUES (?, ?)",
        )
        .bind(family.as_str())
        .bind(Utc::now().to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn secret_family(&self, family: &ThreadId) -> Result<SecretFamilyRecord, JournalError> {
        let marked: Option<String> =
            sqlx::query_scalar("SELECT family FROM daemon_secret_families WHERE family = ?")
                .bind(family.as_str())
                .fetch_optional(&self.pool)
                .await?;
        let since: Option<String> = sqlx::query_scalar(
            "SELECT value FROM daemon_journal_meta WHERE key = 'secret_families_since'",
        )
        .fetch_optional(&self.pool)
        .await?;
        Ok(SecretFamilyRecord {
            marked: marked.is_some(),
            tracked_since: since
                .and_then(|since| DateTime::parse_from_rfc3339(&since).ok())
                .map(|since| since.with_timezone(&Utc)),
        })
    }

    async fn scrubbed_transcript(
        &self,
        thread_id: &ThreadId,
        task_id: &str,
    ) -> Result<Vec<ScrubbedTranscriptEntry>, JournalError> {
        let rows = sqlx::query(
            "SELECT item_id, touched, entry_json FROM daemon_scrubbed_transcripts
             WHERE thread_id = ? AND task_id = ?",
        )
        .bind(thread_id.as_str())
        .bind(task_id)
        .fetch_all(&self.pool)
        .await?;
        let mut entries = Vec::with_capacity(rows.len());
        for row in rows {
            let json: String = row.try_get("entry_json")?;
            // A row that no longer reads is no copy: its entry is withheld.
            let Ok(entry) = serde_json::from_str(&json) else {
                continue;
            };
            entries.push(ScrubbedTranscriptEntry {
                item_id: row.try_get("item_id")?,
                touched: u64::try_from(row.try_get::<i64, _>("touched")?).unwrap_or(0),
                entry,
            });
        }
        Ok(entries)
    }

    async fn keep_scrubbed_transcript(
        &self,
        thread_id: &ThreadId,
        task_id: &str,
        entries: &[ScrubbedTranscriptEntry],
    ) -> Result<(), JournalError> {
        if entries.is_empty() {
            return Ok(());
        }
        let mut tx = self.pool.begin().await?;
        for kept in entries {
            sqlx::query(
                "INSERT INTO daemon_scrubbed_transcripts
                    (thread_id, task_id, item_id, touched, entry_json)
                 VALUES (?, ?, ?, ?, ?)
                 ON CONFLICT(thread_id, task_id, item_id) DO UPDATE SET
                    touched = excluded.touched,
                    entry_json = excluded.entry_json
                 WHERE excluded.touched >= daemon_scrubbed_transcripts.touched",
            )
            .bind(thread_id.as_str())
            .bind(task_id)
            .bind(&kept.item_id)
            .bind(i64::try_from(kept.touched).unwrap_or(i64::MAX))
            .bind(serde_json::to_string(&kept.entry)?)
            .execute(&mut *tx)
            .await?;
        }
        tx.commit().await?;
        Ok(())
    }

    async fn list_imported_sources(&self) -> Result<Vec<ImportedSourceRecord>, JournalError> {
        let rows = sqlx::query(
            "SELECT source_key, thread_id, path, imported_at
             FROM daemon_imported_sources ORDER BY imported_at ASC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let imported_at: String = row.try_get("imported_at")?;
            records.push(ImportedSourceRecord {
                key: row.try_get("source_key")?,
                thread_id: ThreadId::new(row.try_get::<String, _>("thread_id")?),
                path: row.try_get("path")?,
                imported_at: DateTime::parse_from_rfc3339(&imported_at)
                    .map(|value| value.with_timezone(&Utc))
                    .unwrap_or_else(|_| Utc::now()),
            });
        }
        Ok(records)
    }

    async fn record_imported_source(
        &self,
        record: &ImportedSourceRecord,
    ) -> Result<(), JournalError> {
        sqlx::query(
            "INSERT INTO daemon_imported_sources (source_key, thread_id, path, imported_at)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(source_key) DO UPDATE SET
                thread_id = excluded.thread_id,
                path = excluded.path,
                imported_at = excluded.imported_at",
        )
        .bind(&record.key)
        .bind(record.thread_id.as_str())
        .bind(&record.path)
        .bind(record.imported_at.to_rfc3339())
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn commit_thread_import(
        &self,
        claim: &ImportedSourceRecord,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
    ) -> Result<Option<Vec<u64>>, JournalError> {
        // One transaction: the claim, the thread row, the domain log and the
        // wire log commit together or not at all. A concurrent run loses the
        // claim insert and writes nothing; a crash rolls everything back, so
        // the retry is still the conversation's first import.
        let plan = RowPlan::of(meta)?;
        let mut written = self.written.lock().await;
        let previous = written.remove(&meta.thread_id);
        let result = self
            .import_in_one_commit(previous.as_ref(), &plan, claim, meta, domain, wire)
            .await;
        let outcome = match &result {
            Ok(Some((_, row))) => RowOutcome::Committed { row: *row },
            Ok(None) => RowOutcome::Untouched,
            Err(_) => RowOutcome::Failed,
        };
        self.settle_row(&mut written, &meta.thread_id, plan.print, previous, outcome);
        let seqs = result?.map(|(seqs, _)| seqs);
        if let Some(seqs) = &seqs {
            self.count_commit(seqs.len());
        }
        Ok(seqs)
    }
}

/// The active index and retired primary key are read in one snapshot.
async fn owns_session_on(
    conn: &mut sqlx::SqliteConnection,
    harness: &str,
    id: &str,
) -> Result<bool, JournalError> {
    Ok(sqlx::query_scalar(
        "SELECT EXISTS(SELECT 1 FROM daemon_threads WHERE harness = ?1 AND resume_id = ?2)
             OR EXISTS(SELECT 1 FROM daemon_retired_sessions WHERE harness = ?1 AND resume_id = ?2)",
    )
    .bind(harness)
    .bind(id)
    .fetch_one(conn)
    .await?)
}

impl SqliteJournal {
    /// [`Journal::commit_thread_import`]'s transaction, with the row cache
    /// held by the caller.
    async fn import_in_one_commit(
        &self,
        previous: Option<&RowPrint>,
        plan: &RowPlan,
        claim: &ImportedSourceRecord,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
    ) -> Result<Option<(Vec<u64>, bool)>, JournalError> {
        let mut tx = self.pool.begin().await?;
        let claimed = sqlx::query(
            "INSERT INTO daemon_imported_sources (source_key, thread_id, path, imported_at)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(source_key) DO NOTHING",
        )
        .bind(&claim.key)
        .bind(claim.thread_id.as_str())
        .bind(&claim.path)
        .bind(claim.imported_at.to_rfc3339())
        .execute(&mut *tx)
        .await?;
        // The claim insert took SQLite's writer lock. A session picked up
        // since discovery must roll back that claim along with the import.
        if claimed.rows_affected() == 0 {
            tx.rollback().await?;
            return Ok(None);
        }
        if let Some(id) = meta.resume_id.as_deref()
            && owns_session_on(&mut tx, &plan.values.harness, id).await?
        {
            tx.rollback().await?;
            return Ok(None);
        }
        let row = write_thread_row_on(&mut tx, previous, meta, plan).await?;
        crate::import::registration::remember(&mut tx, meta).await?;
        if !domain.is_empty() {
            SqliteEventStore::append_in(&mut tx, &meta.thread_id, domain).await?;
        }
        let seqs = if wire.is_empty() {
            Vec::new()
        } else {
            append_wire_on(&mut tx, &meta.thread_id, wire).await?
        };
        tx.commit().await?;
        Ok(Some((seqs, row)))
    }
}

impl SqliteJournal {
    /// The rows the page walk visited: the page plus one lookahead row.
    ///
    /// The recursive walk takes one row at a time over the (thread_id, seq)
    /// index and stops as soon as the page would pass its byte budget or its
    /// row cap, so the database reads one page instead of the whole replay.
    /// The first row is taken unconditionally, which keeps an oversized event
    /// whole.
    ///
    /// The walk also yields the first row that did not fit, marked `stopped`.
    /// Only that flag comes out of the walk: neither its text nor its length is
    /// carried, and the outer select reads a body only for the rows the page
    /// accepted. A rejected event is therefore never fetched, however large it
    /// is. Its presence is the page's `more` flag, and the answer comes from
    /// inside the same statement as the page, inside one implicit read
    /// transaction, so an append cannot land between them and turn an empty
    /// page into `more=true` with an unchanged cursor. The tests check this
    /// through `page_hook` and measure the query's SQLite VM steps and the
    /// largest allocation it makes, so a walk that scanned the thread only to
    /// trim its output fails them.
    ///
    /// The budget counts each row's stored `event_json` bytes, not the event
    /// re-serialized by this build. `octet_length` keeps SQLite from loading a
    /// row's text just to measure it. A page boundary for history written by an
    /// older protocol version can therefore land elsewhere than a
    /// re-serialized count would put it; nothing is lost either way, because
    /// the next page starts at the following seq, and the outbound frame of a
    /// paired session is chunked below the transport's frame limit regardless
    /// of its size.
    async fn page_rows(
        &self,
        thread_id: &ThreadId,
        after: u64,
        max_events: usize,
        max_bytes: usize,
        skip_summaries: bool,
    ) -> Result<Vec<PageRow>, JournalError> {
        self.page_rows_below(
            thread_id,
            after,
            i64::MAX,
            max_events,
            max_bytes,
            skip_summaries,
        )
        .await
    }

    /// [`Self::page_rows`] over the events below `before` only (ADR-229).
    async fn page_rows_below(
        &self,
        thread_id: &ThreadId,
        after: u64,
        before: i64,
        max_events: usize,
        max_bytes: usize,
        skip_summaries: bool,
    ) -> Result<Vec<PageRow>, JournalError> {
        // With `skip_summaries`, a `thread_upserted` row is walked (so the
        // page's end moves past it) but costs nothing against either limit
        // and its text is not selected. A page only stops once it holds one
        // event it keeps, so the first kept event always fits, as before.
        // Both CASE and COALESCE are lazy. Only an older, unconverted
        // row small enough to be a summary needs its body for this test.
        let rows = sqlx::query(
            "WITH RECURSIVE page(seq, used, n, stopped, skipped) AS (
                 SELECT first.seq,
                        CASE WHEN first.skip THEN 0 ELSE octet_length(first.event_json) END,
                        CASE WHEN first.skip THEN 0 ELSE 1 END,
                        0,
                        first.skip
                   FROM (SELECT seq, event_json,
                                CASE WHEN NOT ?5 THEN 0
                                     WHEN octet_length(event_json) > 65536 THEN 0
                                     ELSE COALESCE(
                                         (SELECT kind FROM daemon_event_headers
                                           WHERE seq = daemon_wire_events.seq),
                                         json_extract(event_json, '$.type')
                                     ) = 'thread_upserted'
                                END AS skip
                           FROM daemon_wire_events
                          WHERE thread_id = ?1
                            AND seq = (SELECT MIN(seq) FROM daemon_wire_events
                                        WHERE thread_id = ?1 AND seq > ?2 AND seq < ?6)) AS first
                 UNION ALL
                 SELECT next.seq,
                        page.used + CASE WHEN next.skip THEN 0
                                         ELSE octet_length(next.event_json) END,
                        page.n + CASE WHEN next.skip THEN 0 ELSE 1 END,
                        CASE WHEN page.n > 0
                                  AND (page.n >= ?4
                                       OR (NOT next.skip
                                           AND page.used + octet_length(next.event_json) > ?3))
                             THEN 1 ELSE 0 END,
                        next.skip
                   FROM page
                   JOIN (SELECT seq, event_json,
                                CASE WHEN NOT ?5 THEN 0
                                     WHEN octet_length(event_json) > 65536 THEN 0
                                     ELSE COALESCE(
                                         (SELECT kind FROM daemon_event_headers
                                           WHERE seq = daemon_wire_events.seq),
                                         json_extract(event_json, '$.type')
                                     ) = 'thread_upserted'
                                END AS skip
                           FROM daemon_wire_events
                          WHERE thread_id = ?1) AS next
                     ON next.seq = (SELECT MIN(seq) FROM daemon_wire_events
                                     WHERE thread_id = ?1 AND seq > page.seq AND seq < ?6)
                  WHERE page.stopped = 0
             )
             SELECT page.seq, events.event_json, page.stopped, page.skipped
               FROM page
               LEFT JOIN daemon_wire_events AS events
                 ON events.thread_id = ?1
                AND events.seq = page.seq
                AND page.stopped = 0
                AND page.skipped = 0
              ORDER BY page.seq",
        )
        .bind(thread_id.as_str())
        .bind(after as i64)
        .bind(max_bytes as i64)
        .bind(max_events as i64)
        .bind(skip_summaries)
        .bind(before)
        .fetch_all(&self.reader)
        .await?;

        let mut page = Vec::with_capacity(rows.len());
        for row in rows {
            page.push(PageRow {
                seq: row.try_get::<i64, _>("seq")? as u64,
                event_json: row.try_get("event_json")?,
                stopped: row.try_get::<i64, _>("stopped")? != 0,
                skipped: row.try_get::<i64, _>("skipped")? != 0,
            });
        }
        Ok(page)
    }

    /// One transaction for a thread row, its events and the marks that go with
    /// them: a prompt no provider has taken yet, and the steers that belong to
    /// the running turn.
    async fn append_with_marks(
        &self,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
        pending_item: Option<&str>,
        steer_items: &[&str],
        receipt: Option<&SendReceipt>,
    ) -> Result<Vec<u64>, JournalError> {
        // One transaction: the thread row, the domain log and the wire log
        // commit together or not at all, so a crash or a failed insert cannot
        // leave a domain event without its wire event. A sent prompt's
        // undelivered marker belongs to the same commit for the same reason.
        let plan = RowPlan::of(meta)?;
        let mut written = self.written.lock().await;
        // Nothing to write at all: an unchanged row and no events or marks.
        if domain.is_empty()
            && wire.is_empty()
            && pending_item.is_none()
            && steer_items.is_empty()
            && receipt.is_none()
            && matches!(meta.provider_turns, ProviderTurns::Unchanged)
            && written.get(&meta.thread_id) == Some(&plan.print)
        {
            return Ok(Vec::new());
        }
        let previous = written.remove(&meta.thread_id);
        let result = self
            .append_in_one_commit(
                previous.as_ref(),
                &plan,
                meta,
                domain,
                wire,
                pending_item,
                steer_items,
                receipt,
            )
            .await;
        let outcome = match &result {
            Ok((_, row)) => RowOutcome::Committed { row: *row },
            Err(_) => RowOutcome::Failed,
        };
        // A test can drop this write here, after its commit and before the
        // cache is settled.
        #[cfg(test)]
        self.pause_after_commit().await;
        self.settle_row(&mut written, &meta.thread_id, plan.print, previous, outcome);
        let (seqs, _) = result?;
        self.count_commit(seqs.len());
        Ok(seqs)
    }

    /// [`Self::append_with_marks`]'s transaction, with the row cache held by
    /// the caller. Returns the wire sequences and whether a row was written.
    #[allow(clippy::too_many_arguments)]
    async fn append_in_one_commit(
        &self,
        previous: Option<&RowPrint>,
        plan: &RowPlan,
        meta: &ThreadMeta,
        domain: &[ThreadEvent],
        wire: &[Event],
        pending_item: Option<&str>,
        steer_items: &[&str],
        receipt: Option<&SendReceipt>,
    ) -> Result<(Vec<u64>, bool), JournalError> {
        let mut tx = self.pool.begin().await?;
        let row = write_thread_row_on(&mut tx, previous, meta, plan).await?;
        if !domain.is_empty() {
            SqliteEventStore::append_in(&mut tx, &meta.thread_id, domain).await?;
        }
        // A broken watch has no in-memory registration for a hook to
        // remove. Retire it with settlement itself, under the same record
        // lock as registration. A later reopen can safely start new watches.
        if domain.iter().any(|event| {
            matches!(
                event,
                ThreadEvent::Settled { .. } | ThreadEvent::Archived { .. }
            )
        }) {
            sqlx::query("DELETE FROM daemon_pr_watches WHERE thread_id=?")
                .bind(meta.thread_id.as_str())
                .execute(&mut *tx)
                .await?;
            sqlx::query("DELETE FROM daemon_pr_finals WHERE thread_id=?")
                .bind(meta.thread_id.as_str())
                .execute(&mut *tx)
                .await?;
        }
        if let Some(item_id) = pending_item {
            mark_item_pending_on(&mut tx, &meta.thread_id, item_id).await?;
        }
        for item_id in steer_items {
            mark_steer_item_on(&mut tx, &meta.thread_id, item_id).await?;
        }
        let seqs = if wire.is_empty() {
            Vec::new()
        } else {
            append_wire_on(&mut tx, &meta.thread_id, wire).await?
        };
        // A send's answer commits with the events that accepted it (ADR-093),
        // so a resend after a crash finds both or neither.
        if let Some(receipt) = receipt {
            let mut receipt = receipt.clone();
            receipt.seq = seqs.last().copied().unwrap_or(0);
            insert_send_receipt_on(&mut tx, &meta.thread_id, &receipt).await?;
        }
        tx.commit().await?;
        Ok((seqs, row))
    }

    /// Puts a thread's fingerprint back after a write (ADR-124).
    ///
    /// The entry was taken out before the write began, so a write whose
    /// future is dropped anywhere (even after its commit) leaves no entry,
    /// and the next write is a full one instead of trusting a stale print.
    fn settle_row(
        &self,
        written: &mut WrittenRows,
        thread_id: &ThreadId,
        print: RowPrint,
        previous: Option<RowPrint>,
        outcome: RowOutcome,
    ) {
        match outcome {
            RowOutcome::Committed { row } => {
                if row {
                    WriteCounts::add(&self.counts.thread_rows, 1);
                }
                written.insert(thread_id.clone(), print);
            }
            RowOutcome::Untouched => {
                if let Some(previous) = previous {
                    written.insert(thread_id.clone(), previous);
                }
            }
            RowOutcome::Failed => {}
        }
    }

    /// Waits after an append's commit, when a test installed a pause.
    #[cfg(test)]
    async fn pause_after_commit(&self) {
        let pause = self
            .after_commit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some(pause) = pause {
            pause.committed.notify_one();
            pause.resume.notified().await;
        }
    }

    /// Builds the summary index compaction walks, once per database.
    ///
    /// Not at open: on a journal an older daemon filled (a row per streamed
    /// token, never pruned) the build parses every row, about half a second
    /// per million rows with a warm cache and more from a cold disk. The
    /// first compaction pays it once, in the background, and every later
    /// open finds the index already there (ADR-124).
    async fn ensure_summary_index(&self) -> Result<(), JournalError> {
        if self.summary_index.load(Ordering::Acquire) {
            return Ok(());
        }
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_wire_events_summaries
             ON daemon_wire_events (thread_id, seq)
             WHERE json_extract(event_json, '$.type') = 'thread_upserted'",
        )
        .execute(&self.pool)
        .await?;
        self.summary_index.store(true, Ordering::Release);
        Ok(())
    }

    /// The sequence of the completed message `item_id` in `thread_id`,
    /// through the item index.
    async fn message_seq(
        &self,
        thread_id: &ThreadId,
        item_id: &str,
    ) -> Result<Option<u64>, JournalError> {
        let seq: Option<i64> = sqlx::query_scalar(
            "SELECT MIN(seq) FROM daemon_wire_events
              WHERE json_extract(event_json, '$.item.item_id') = ?2
                AND json_extract(event_json, '$.type') = 'item_completed'
                AND thread_id = ?1",
        )
        .bind(thread_id.as_str())
        .bind(item_id)
        .fetch_one(&self.reader)
        .await?;
        Ok(seq.and_then(|seq| u64::try_from(seq).ok()))
    }

    /// Builds the streamed-delta index on first use, in the background
    /// compaction, for the same reason as the summary index: on an older
    /// daemon's large journal the build parses every row (ADR-229).
    async fn ensure_delta_index(&self) -> Result<(), JournalError> {
        if self.delta_index.load(Ordering::Acquire) {
            return Ok(());
        }
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_wire_events_deltas
             ON daemon_wire_events (thread_id, json_extract(event_json, '$.item_id'), seq)
             WHERE json_extract(event_json, '$.type') = 'message_delta'",
        )
        .execute(&self.pool)
        .await?;
        self.delta_index.store(true, Ordering::Release);
        Ok(())
    }

    fn count_commit(&self, wire_events: usize) {
        WriteCounts::add(&self.counts.commits, 1);
        WriteCounts::add(&self.counts.wire_events, wire_events as u64);
    }

    /// What this journal has written since it opened (ADR-124).
    pub fn write_counts(&self) -> WriteCountsSnapshot {
        self.counts.snapshot()
    }
    /// How many times a thread's whole log was read since this journal (or
    /// any clone of it) opened.
    #[cfg(test)]
    pub(crate) fn whole_thread_reads(&self) -> usize {
        self.whole_reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Keeps the one writer connection, as a long job does, until the answer
    /// drops.
    #[cfg(test)]
    pub(crate) async fn hold_writer(&self) -> sqlx::pool::PoolConnection<sqlx::Sqlite> {
        self.pool.acquire().await.expect("the writer")
    }

    /// The identity a test hook matches against.
    #[cfg(test)]
    pub(crate) fn test_instance(&self) -> u64 {
        self.instance
    }
}

#[cfg(test)]
impl SqliteJournal {
    /// Stores a raw `next_run_at` so an upgrade test can write a timestamp the
    /// daemon cannot decode.
    pub(crate) async fn set_raw_next_run_at(
        &self,
        task_id: &ScheduleTaskId,
        raw: Option<&str>,
    ) -> Result<(), JournalError> {
        sqlx::query("UPDATE daemon_schedules SET next_run_at = ? WHERE task_id = ?")
            .bind(raw)
            .bind(task_id.as_str())
            .execute(&self.pool)
            .await?;
        Ok(())
    }

    /// The stored `next_run_at` exactly as written, undecoded.
    pub(crate) async fn raw_next_run_at(
        &self,
        task_id: &ScheduleTaskId,
    ) -> Result<Option<String>, JournalError> {
        let row = sqlx::query("SELECT next_run_at FROM daemon_schedules WHERE task_id = ?")
            .bind(task_id.as_str())
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let raw: Option<String> = row.try_get("next_run_at")?;
        Ok(raw)
    }
}

/// Inserts one run row inside a transaction and fills in its durable id.
async fn insert_schedule_run(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    run: &mut ScheduleRun,
) -> Result<(), JournalError> {
    let outcome = serde_json::to_string(&run.outcome)?;
    let outcome = outcome.trim_matches('"').to_owned();
    let result = sqlx::query(
        "INSERT INTO daemon_schedule_runs
            (task_id, scheduled_for, started_at, thread_id, outcome, detail)
         VALUES (?, ?, ?, ?, ?, ?)",
    )
    .bind(run.task_id.as_str())
    .bind(run.scheduled_for.map(|at| at.to_rfc3339()))
    .bind(run.started_at.to_rfc3339())
    .bind(run.thread_id.as_ref().map(ThreadId::as_str))
    .bind(outcome)
    .bind(run.detail.as_deref())
    .execute(&mut **tx)
    .await?;
    run.run_id = result.last_insert_rowid() as u64;
    Ok(())
}

/// Keeps only the newest `keep` runs of one task inside a transaction.
async fn trim_schedule_runs(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    task_id: &ScheduleTaskId,
    keep: usize,
) -> Result<(), JournalError> {
    // Seed from an older journal before its last Started row falls out of
    // the bounded history. Later skips never clear the previous thread.
    sqlx::query("UPDATE daemon_schedules SET previous_thread_id=COALESCE((
        SELECT thread_id FROM daemon_schedule_runs WHERE task_id=daemon_schedules.task_id AND outcome='started' AND thread_id IS NOT NULL ORDER BY run_id DESC LIMIT 1),previous_thread_id) WHERE task_id=?")
        .bind(task_id.as_str()).execute(&mut **tx).await?;
    let keep = i64::try_from(keep.max(1)).unwrap_or(i64::MAX);
    sqlx::query(
        "DELETE FROM daemon_schedule_runs
         WHERE task_id = ? AND run_id NOT IN (
            SELECT run_id FROM daemon_schedule_runs
            WHERE task_id = ? ORDER BY run_id DESC LIMIT ?
         )",
    )
    .bind(task_id.as_str())
    .bind(task_id.as_str())
    .bind(keep)
    .execute(&mut **tx)
    .await?;
    Ok(())
}

/// The effort and fast tier a task names, with what they were chosen for.
///
/// An older daemon that edits the task's harness or model does not know them,
/// and another model may not take them, so they count only while it is the
/// same (ADR-250).
#[derive(Debug, PartialEq, Serialize, Deserialize)]
pub(crate) struct ScheduleTuning {
    harness: HarnessKind,
    agent_id: Option<String>,
    model: String,
    reasoning_effort: Option<String>,
    fast: Option<bool>,
    /// Keep a returned slot across a pause, independently of model edits.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    once_retry: Option<(String, DateTime<Utc>, u32)>,
    /// The delay belongs only to this revision of the returned slot.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    once_retry_at: Option<(DateTime<Utc>, DateTime<Utc>)>,
}

impl ScheduleTuning {
    fn json_of(task: &ScheduleTask) -> Result<Option<String>, JournalError> {
        if task.reasoning_effort.is_none() && task.fast.is_none() && task.once_retry.is_none() {
            return Ok(None);
        }
        Ok(Some(serde_json::to_string(&Self {
            harness: task.harness,
            agent_id: task.agent_id.clone(),
            model: task.model.clone(),
            reasoning_effort: task.reasoning_effort.clone(),
            fast: task.fast,
            once_retry_at: task.once_retry_at.map(|at| (task.updated_at, at)),
            once_retry: task.once_retry.and_then(|(due, failures)| {
                Some((task.schedule.once_slot(&task.timezone)?, due, failures))
            }),
        })?))
    }

    /// Gives `task` the values, unless it has another model by now.
    fn apply(self, task: &mut ScheduleTask) {
        if let Some((slot, due, failures)) = self.once_retry
            && task.schedule.once_slot(&task.timezone).as_ref() == Some(&slot)
        {
            task.once_retry = Some((due, failures));
            if let Some((revision, at)) = self.once_retry_at
                && revision == task.updated_at
            {
                task.once_retry_at = Some(at);
            }
        }
        if self.harness == task.harness
            && self.agent_id == task.agent_id
            && self.model == task.model
        {
            task.reasoning_effort = self.reasoning_effort;
            task.fast = self.fast;
        }
    }
}

/// An older scheduler sees only the clock and spent marker. Keep both
/// current from acceptance through any intervening writes of the live
/// task, which still carries the returned slot until history commits.
/// A change of date, time or zone drops that slot from the tuning.
async fn spend_accepted_retry(
    conn: &mut sqlx::SqliteConnection,
    task_id: &str,
) -> Result<(), JournalError> {
    sqlx::query(
        "UPDATE daemon_schedules SET once_consumed=1,
         once_slot=json_extract(tuning_json,'$.once_retry[0]'), next_run_at=NULL,
         tuning_json=json_remove(tuning_json,'$.once_retry','$.once_retry_at')
         WHERE task_id=? AND launch_state='accepted'
           AND json_extract(launch_json,'$.trigger')='Manual'
           AND json_type(tuning_json,'$.once_retry[0]')='text'",
    )
    .bind(task_id)
    .execute(conn)
    .await?;
    Ok(())
}

/// Inserts or replaces one task row inside a transaction.
pub(crate) async fn upsert_schedule_row(
    tx: &mut sqlx::Transaction<'_, sqlx::Sqlite>,
    task: &ScheduleTask,
) -> Result<(), JournalError> {
    let harness = serde_json::to_string(&task.harness)?;
    let harness = harness.trim_matches('"').to_owned();
    let runtime_mode = serde_json::to_string(&task.runtime_mode)?;
    let runtime_mode = runtime_mode.trim_matches('"').to_owned();
    let destination = serde_json::to_string(&task.destination)?;
    let destination = destination.trim_matches('"').to_owned();
    let schedule_json = serde_json::to_string(&task.schedule)?;
    let webhook_filters = task
        .webhook_filters
        .as_ref()
        .filter(|filters| !filters.is_empty())
        .map(serde_json::to_string)
        .transpose()?;
    sqlx::query(
        "INSERT INTO daemon_schedules
            (task_id, name, host, workspace_path, harness, agent_id, model,
             runtime_mode, prompt, schedule_json, timezone, destination, enabled,
             thread_id, webhook_secret, once_consumed, once_slot, next_run_at, created_at, updated_at,
             tuning_json, webhook_filters)
         VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
         ON CONFLICT(task_id) DO UPDATE SET
            name = excluded.name,
            host = excluded.host,
            workspace_path = excluded.workspace_path,
            harness = excluded.harness,
            agent_id = excluded.agent_id,
            model = excluded.model,
            runtime_mode = excluded.runtime_mode,
            prompt = excluded.prompt,
            schedule_json = excluded.schedule_json,
            timezone = excluded.timezone,
            destination = excluded.destination,
            enabled = excluded.enabled,
            thread_id = excluded.thread_id,
            webhook_secret = excluded.webhook_secret,
            once_consumed = excluded.once_consumed,
            once_slot = excluded.once_slot,
            next_run_at = CASE WHEN launch_state='accepted'
                AND json_extract(launch_json,'$.trigger')='Scheduled'
                AND julianday(excluded.next_run_at)=julianday(json_extract(launch_json,'$.task.next_run_at'))
                THEN next_run_at ELSE excluded.next_run_at END,
            updated_at = excluded.updated_at,
            tuning_json = excluded.tuning_json,
            webhook_filters = excluded.webhook_filters",
    )
    .bind(task.task_id.as_str())
    .bind(&task.name)
    .bind(task.host.as_str())
    .bind(&task.workspace_path)
    .bind(harness)
    .bind(task.agent_id.as_deref())
    .bind(&task.model)
    .bind(runtime_mode)
    .bind(&task.prompt)
    .bind(schedule_json)
    .bind(&task.timezone)
    .bind(destination)
    .bind(task.enabled as i64)
    .bind(task.thread_id.as_ref().map(ThreadId::as_str))
    .bind(webhook_secret_of(task))
    .bind(task.once_consumed as i64)
    .bind(task.once_consumed_slot.as_deref())
    .bind(task.next_run_at.map(|at| at.to_rfc3339()))
    .bind(task.created_at.to_rfc3339())
    .bind(task.updated_at.to_rfc3339())
    .bind(ScheduleTuning::json_of(task)?)
    .bind(webhook_filters)
    .execute(&mut **tx)
    .await?;
    if task.once_retry.is_some() {
        spend_accepted_retry(tx, task.task_id.as_str()).await?;
    }
    Ok(())
}

/// The webhook secret embedded in a task's public path.
fn webhook_secret_of(task: &ScheduleTask) -> Option<&str> {
    task.webhook_path
        .as_deref()
        .and_then(|path| path.strip_prefix("/webhooks/"))
        .filter(|secret| !secret.is_empty())
}

fn decode_enum<T: serde::de::DeserializeOwned>(
    value: &str,
    column: &str,
) -> Result<T, JournalError> {
    serde_json::from_str(&format!("\"{value}\"")).map_err(|error| {
        JournalError::Database(sqlx::Error::Protocol(format!(
            "unknown value {value:?} in {column}: {error}"
        )))
    })
}

fn schedule_task_from_row(row: sqlx::sqlite::SqliteRow) -> Result<ScheduleTask, JournalError> {
    let task_id: String = row.try_get("task_id")?;
    let harness: String = row.try_get("harness")?;
    let runtime_mode: String = row.try_get("runtime_mode")?;
    let destination: String = row.try_get("destination")?;
    let schedule_json: String = row.try_get("schedule_json")?;
    let created_at: String = row.try_get("created_at")?;
    let updated_at: String = row.try_get("updated_at")?;
    let next_run_at: Option<String> = row.try_get("next_run_at")?;
    let webhook_secret: Option<String> = row.try_get("webhook_secret")?;
    let webhook_path_set = webhook_secret
        .as_deref()
        .is_some_and(|secret| !secret.is_empty());
    let schedule = serde_json::from_str::<ScheduleSpec>(&schedule_json)?;
    // A row written before the slot identity existed only has the flag; the
    // stored schedule names the slot it spent. The zone joins the identity in
    // `ScheduleService::open`, which migrates this older form.
    let once_slot: Option<String> = row.try_get("once_slot")?;
    let legacy_consumed: i64 = row.try_get("once_consumed")?;
    let once_consumed_slot = once_slot.or_else(|| {
        if legacy_consumed == 0 {
            None
        } else {
            schedule.legacy_once_slot()
        }
    });
    let once_consumed = once_consumed_slot.is_some();
    let timezone: String = row.try_get("timezone")?;
    let webhook_filters = match row.try_get::<Option<String>, _>("webhook_filters")? {
        Some(json) => serde_json::from_str(&json)?,
        None => Vec::new(),
    };
    let tuning = row
        .try_get::<Option<String>, _>("tuning_json")?
        .and_then(|json| serde_json::from_str::<ScheduleTuning>(&json).ok());
    let mut task = ScheduleTask {
        task_id: ScheduleTaskId::new(task_id),
        name: row.try_get("name")?,
        host: HostId::new(row.try_get::<String, _>("host")?),
        workspace_path: row.try_get("workspace_path")?,
        harness: decode_enum(&harness, "daemon_schedules.harness")?,
        agent_id: row.try_get("agent_id")?,
        model: row.try_get("model")?,
        reasoning_effort: None,
        fast: None,
        runtime_mode: decode_enum(&runtime_mode, "daemon_schedules.runtime_mode")?,
        prompt: row.try_get("prompt")?,
        schedule,
        webhook_filters: Some(webhook_filters),
        webhook_filtered: None,
        timezone,
        destination: serde_json::from_str::<ScheduleDestination>(&format!("\"{destination}\""))
            .map_err(|error| {
                JournalError::Database(sqlx::Error::Protocol(format!(
                    "unknown destination {destination:?}: {error}"
                )))
            })?,
        enabled: row.try_get::<i64, _>("enabled")? != 0,
        thread_id: row
            .try_get::<Option<String>, _>("thread_id")?
            .map(ThreadId::new),
        webhook_path: webhook_secret
            .filter(|secret| !secret.is_empty())
            .map(|secret| format!("/webhooks/{secret}")),
        webhook_path_set,
        once_consumed,
        once_consumed_slot,
        once_retry: None,
        once_retry_at: None,
        next_run_at: next_run_at.and_then(|at| {
            DateTime::parse_from_rfc3339(&at)
                .ok()
                .map(|value| value.with_timezone(&Utc))
        }),
        last_run: None,
        created_at: DateTime::parse_from_rfc3339(&created_at)
            .map(|value| value.with_timezone(&Utc))
            .map_err(|error| {
                JournalError::Database(sqlx::Error::Protocol(format!(
                    "unparsable created_at {created_at:?} in daemon_schedules: {error}"
                )))
            })?,
        updated_at: DateTime::parse_from_rfc3339(&updated_at)
            .map(|value| value.with_timezone(&Utc))
            .map_err(|error| {
                JournalError::Database(sqlx::Error::Protocol(format!(
                    "unparsable updated_at {updated_at:?} in daemon_schedules: {error}"
                )))
            })?,
    };
    if let Some(tuning) = tuning {
        tuning.apply(&mut task);
    }
    Ok(task)
}

fn schedule_run_from_row(row: sqlx::sqlite::SqliteRow) -> Result<ScheduleRun, JournalError> {
    let run_id: i64 = row.try_get("run_id")?;
    let task_id: String = row.try_get("task_id")?;
    let scheduled_for: Option<String> = row.try_get("scheduled_for")?;
    let started_at: String = row.try_get("started_at")?;
    let outcome: String = row.try_get("outcome")?;
    Ok(ScheduleRun {
        run_id: u64::try_from(run_id).map_err(|_| {
            JournalError::Database(sqlx::Error::Protocol(format!(
                "run id {run_id} does not fit in daemon_schedule_runs"
            )))
        })?,
        task_id: ScheduleTaskId::new(task_id),
        scheduled_for: scheduled_for.and_then(|at| {
            DateTime::parse_from_rfc3339(&at)
                .ok()
                .map(|value| value.with_timezone(&Utc))
        }),
        started_at: DateTime::parse_from_rfc3339(&started_at)
            .map(|value| value.with_timezone(&Utc))
            .map_err(|error| {
                JournalError::Database(sqlx::Error::Protocol(format!(
                    "unparsable started_at {started_at:?} in daemon_schedule_runs: {error}"
                )))
            })?,
        thread_id: row
            .try_get::<Option<String>, _>("thread_id")?
            .map(ThreadId::new),
        outcome: decode_enum::<ScheduleRunOutcome>(&outcome, "daemon_schedule_runs.outcome")?,
        detail: row.try_get("detail")?,
    })
}

/// The cached outcome on one `daemon_pr_links` row.
///
/// A row whose outcome cannot be read (an unknown state, a broken time) is
/// treated as never read: the sweep reads the PR again rather than failing
/// the thread's links.
fn pr_link_outcome_from_row(row: &sqlx::sqlite::SqliteRow) -> Option<PrLinkOutcome> {
    let text = |column: &str| row.try_get::<Option<String>, _>(column).ok().flatten();
    let time = |column: &str| {
        text(column).and_then(|value| {
            DateTime::parse_from_rfc3339(&value)
                .ok()
                .map(|value| value.with_timezone(&Utc))
        })
    };
    let state = match text("state")?.as_str() {
        "merged" => PrLinkEnd::Merged,
        "closed" => PrLinkEnd::Closed,
        _ => return None,
    };
    Some(PrLinkOutcome {
        state,
        merged_at: time("merged_at"),
        closed_at: time("closed_at"),
        checked_at: time("checked_at")?,
    })
}

fn pr_link_from_row(row: sqlx::sqlite::SqliteRow) -> Result<PrLinkRecord, JournalError> {
    let forge: String = row.try_get("forge")?;
    let linked_at: String = row.try_get("linked_at")?;
    let number: i64 = row.try_get("number")?;
    let outcome = pr_link_outcome_from_row(&row);
    Ok(PrLinkRecord {
        thread_id: ThreadId::new(row.try_get::<String, _>("thread_id")?),
        account_id: row.try_get("account_id")?,
        repo: ForgeRepoRef {
            forge: ForgeKind::parse(&forge).ok_or_else(|| {
                JournalError::Database(sqlx::Error::Protocol(format!(
                    "unknown forge slug {forge:?} in daemon_pr_links"
                )))
            })?,
            base_url: row.try_get("base_url")?,
            owner: row.try_get("owner")?,
            repo: row.try_get("repo")?,
        },
        number: u32::try_from(number).map_err(|_| {
            JournalError::Database(sqlx::Error::Protocol(format!(
                "PR number {number} does not fit in daemon_pr_links"
            )))
        })?,
        linked_at: DateTime::parse_from_rfc3339(&linked_at)
            .map(|value| value.with_timezone(&Utc))
            .map_err(|error| {
                JournalError::Database(sqlx::Error::Protocol(format!(
                    "unparsable linked_at {linked_at:?} in daemon_pr_links: {error}"
                )))
            })?,
        outcome,
    })
}

fn final_key(repo: &ForgeRepoRef, number: u32) -> Result<String, serde_json::Error> {
    serde_json::to_string(&(
        repo.forge.slug(),
        &repo.base_url,
        &repo.owner,
        &repo.repo,
        number,
    ))
}

fn final_watch(row: &sqlx::sqlite::SqliteRow) -> Option<StoredPrWatch> {
    let watch: StoredPrWatch = serde_json::from_str(row.try_get("payload").ok()?).ok()?;
    let thread: Option<&str> = row.try_get("thread_id").ok()?;
    let key: Option<&str> = row.try_get("pr_key").ok()?;
    if watch.told.as_deref() != Some(crate::pr_links::FINAL_NOTICE)
        || !match (thread, key) {
            (None, None) => true, // A valid row written by an older daemon.
            (Some(id), Some(pr)) => {
                id == watch.thread_id.as_str() && pr == final_key(&watch.repo, watch.number).ok()?
            }
            _ => false,
        }
    {
        return None;
    }
    Some(watch)
}

async fn save_final_on(
    conn: &mut sqlx::SqliteConnection,
    mut watch: StoredPrWatch,
) -> Result<(), JournalError> {
    watch.told = Some(crate::pr_links::FINAL_NOTICE.into());
    sqlx::query("INSERT INTO daemon_pr_finals(payload,thread_id,pr_key) VALUES(?,?,?)")
        .bind(serde_json::to_string(&watch)?)
        .bind(watch.thread_id.as_str())
        .bind(final_key(&watch.repo, watch.number)?)
        .execute(&mut *conn)
        .await?;
    Ok(())
}

/// What [`pr_watch_from_row`] reads.
pub(crate) const PR_WATCH_COLUMNS: &str = "thread_id, account_id, forge, base_url, owner, repo, \
     number, client_id, family, ceiling, watched_at, told";

pub(crate) fn pr_watch_from_row(
    row: sqlx::sqlite::SqliteRow,
) -> Result<StoredPrWatch, JournalError> {
    let forge: String = row.try_get("forge")?;
    let number: i64 = row.try_get("number")?;
    let client_id: Option<String> = row.try_get("client_id")?;
    let family: Option<String> = row.try_get("family")?;
    let ceiling: Option<String> = row.try_get("ceiling")?;
    let grant = match (client_id, family) {
        (Some(client_id), Some(family)) => Some(crate::pr_links::WatchGrant {
            client_id,
            family,
            ceiling: ceiling
                .map(|value| {
                    serde_json::from_str(&value).map_err(|error| {
                        JournalError::Database(sqlx::Error::Protocol(format!(
                            "unparsable PR watch ceiling {value:?}: {error}"
                        )))
                    })
                })
                .transpose()?,
        }),
        (None, None) if ceiling.is_none() => None,
        _ => return Err(JournalError::Migration("incomplete PR watch grant".into())),
    };
    let watched_at: String = row.try_get("watched_at")?;
    let told: Option<String> = row.try_get("told")?;
    if told
        .as_deref()
        .is_some_and(|cursor| !crate::pr_links::valid_watch_cursor(cursor))
    {
        return Err(JournalError::Migration("unreadable PR watch cursor".into()));
    }
    Ok(StoredPrWatch {
        dispatch: None,
        thread_id: ThreadId::new(row.try_get::<String, _>("thread_id")?),
        account_id: row.try_get("account_id")?,
        repo: ForgeRepoRef {
            forge: ForgeKind::parse(&forge).ok_or_else(|| {
                JournalError::Database(sqlx::Error::Protocol(format!(
                    "unknown forge slug {forge:?} in daemon_pr_watches"
                )))
            })?,
            base_url: row.try_get("base_url")?,
            owner: row.try_get("owner")?,
            repo: row.try_get("repo")?,
        },
        number: u32::try_from(number).map_err(|_| {
            JournalError::Database(sqlx::Error::Protocol(format!(
                "PR number {number} does not fit in daemon_pr_watches"
            )))
        })?,
        grant,
        watched_at: DateTime::parse_from_rfc3339(&watched_at)
            .map(|value| value.with_timezone(&Utc))
            .map_err(|error| {
                JournalError::Database(sqlx::Error::Protocol(format!(
                    "unparsable watched_at {watched_at:?} in daemon_pr_watches: {error}"
                )))
            })?,
        told,
    })
}

/// The stable, queryable identity of an issue scope.
fn issue_scope_parts(scope: &rein_protocol::IssueScope) -> (&'static str, String) {
    match scope {
        rein_protocol::IssueScope::Forge { repo } => (
            "forge",
            format!(
                "{}|{}|{}|{}",
                repo.forge.slug(),
                repo.base_url,
                repo.owner,
                repo.repo
            ),
        ),
        rein_protocol::IssueScope::Linear { team_id } => ("linear", team_id.clone()),
        rein_protocol::IssueScope::Jira {
            site,
            jira_project_id,
        } => ("jira", format!("{site}|{jira_project_id}")),
    }
}

fn issue_link_from_row(row: sqlx::sqlite::SqliteRow) -> Result<IssueLinkRecord, JournalError> {
    let scope_json: String = row.try_get("scope_json")?;
    let linked_at: String = row.try_get("linked_at")?;
    Ok(IssueLinkRecord {
        thread_id: ThreadId::new(row.try_get::<String, _>("thread_id")?),
        account_id: row.try_get("account_id")?,
        scope: serde_json::from_str(&scope_json).map_err(|error| {
            JournalError::Database(sqlx::Error::Protocol(format!(
                "unparsable issue scope in daemon_issue_links: {error}"
            )))
        })?,
        issue_id: row.try_get("issue_id")?,
        identifier: row.try_get("identifier")?,
        title: row.try_get("title")?,
        linked_at: DateTime::parse_from_rfc3339(&linked_at)
            .map(|value| value.with_timezone(&Utc))
            .map_err(|error| {
                JournalError::Database(sqlx::Error::Protocol(format!(
                    "unparsable linked_at {linked_at:?} in daemon_issue_links: {error}"
                )))
            })?,
    })
}

/// A helper for tests and diagnostics: the JSON shape of a thread row.
pub fn thread_meta_json(meta: &ThreadMeta) -> serde_json::Value {
    json!({
        "thread_id": meta.thread_id,
        "parent_thread_id": meta.parent_thread_id,
        "subagent_id": meta.subagent_id,
        "host": meta.host,
        "harness": meta.harness,
        "agent_id": meta.agent_id,
        "title": meta.title,
        "title_source": meta.title_source.as_str(),
        "workspace_path": meta.workspace_path,
        "model": meta.model,
        "created_at": meta.created_at,
        "runtime_mode": meta.runtime_mode,
        "reasoning_effort": meta.reasoning_effort,
        "fast": meta.fast,
        "worktree": meta.worktree,
        "usage": meta.usage,
        "resume_id": meta.resume_id,
        "agent_fingerprint": meta.agent_fingerprint,
        "parked": meta.parked,
        "pending_rewind": meta.pending_rewind,
        "worktree_identity": meta.worktree_identity,
        "checkout": meta.checkout,
        "on_pull_request": meta.on_pull_request,
    })
}

#[cfg(test)]
mod tests {
    use std::sync::atomic::{AtomicUsize, Ordering};

    #[tokio::test]
    async fn expiry_seeks_by_time_after_upkeep_on_an_old_file() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        sqlx::query("DROP INDEX idx_daemon_receipts_expiry")
            .execute(&journal.pool)
            .await
            .unwrap();
        sqlx::query("WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n < 100000)
            INSERT INTO daemon_send_receipts (thread_id, client_message_id, turn_id, seq, unrecorded, recorded_at)
            SELECT 'thread', n, 'turn', n, 0, ? FROM ids")
            .bind(receipt_time(Utc::now())).execute(&journal.pool).await.unwrap();
        let reopened = SqliteJournal::from_store(journal.store.clone())
            .await
            .unwrap();
        let plan = || async {
            sqlx::query("EXPLAIN QUERY PLAN DELETE FROM daemon_send_receipts WHERE recorded_at < ?")
                .bind(receipt_time(Utc::now() - SEND_RECEIPT_TTL))
                .fetch_one(&reopened.pool)
                .await
                .unwrap()
                .get::<String, _>("detail")
        };
        assert!(!plan().await.contains("idx_daemon_receipts_expiry"));
        reopened.ensure_receipt_index().await.unwrap();
        assert!(plan().await.contains("idx_daemon_receipts_expiry"));
    }

    #[tokio::test]
    async fn settling_removes_even_unreadable_watches_before_reopening() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let owner = meta("owner");
        let now = Utc::now();
        for id in ["owner", "other"] {
            sqlx::query(
                "INSERT INTO daemon_pr_finals(thread_id,pr_key,payload) VALUES (?, 'key', '{')",
            )
            .bind(id)
            .execute(&journal.pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO daemon_pr_watches(thread_id,account_id,forge,base_url,owner,repo,number,watched_at) VALUES (?, 'acct','github','url','org','repo',1,'invalid')")
                .bind(id).execute(&journal.pool).await.unwrap();
        }
        journal
            .append(
                &owner,
                &[ThreadEvent::Settled {
                    settled_at: now,
                    auto: false,
                    migrated: false,
                    at: now,
                }],
                &[],
            )
            .await
            .unwrap();
        journal
            .append(
                &owner,
                &[ThreadEvent::Unsettled {
                    restore: false,
                    restore_unsettled_at: None,
                    at: now,
                }],
                &[],
            )
            .await
            .unwrap();
        for table in ["daemon_pr_watches", "daemon_pr_finals"] {
            let left: Vec<String> = sqlx::query_scalar(&format!("SELECT thread_id FROM {table}"))
                .fetch_all(&journal.pool)
                .await
                .unwrap();
            assert_eq!(left, ["other"]);
        }
    }

    #[tokio::test]
    async fn a_pr_receipt_commits_with_the_send_and_survives_an_older_snapshot() {
        check_pr_receipt(Some(rein_protocol::QueuedMessageId::new("qm_1"))).await;
    }

    #[tokio::test]
    async fn an_immediate_final_notice_also_preserves_the_receipt_for_earlier_remarks() {
        check_pr_receipt(None).await;
    }

    async fn check_pr_receipt(queued_message_id: Option<rein_protocol::QueuedMessageId>) {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_pr_receipt");
        let ticket = format!("{}2:batch", crate::pr_links::RECEIPT_PREFIX);
        let receipt = SendReceipt {
            client_message_id: ticket.clone(),
            turn_id: TurnId::new("turn_1"),
            seq: 7,
            queued_message_id,
            unrecorded: false,
            recorded_at: Utc::now(),
        };
        let before_cursor = r#"{"failure_seen":false,"comment_only_wakes":0}"#;
        let after_cursor = r#"{"failure_seen":true,"comment_only_wakes":1}"#;
        let watch = |number, after| StoredPrWatch {
            thread_id: thread.clone(),
            account_id: "account".into(),
            number,
            grant: None,
            repo: ForgeRepoRef {
                forge: ForgeKind::GitHub,
                base_url: "https://github.com".into(),
                owner: "owner".into(),
                repo: "repo".into(),
            },
            watched_at: Utc::now(),
            told: Some(before_cursor.into()),
            dispatch: Some((ticket.clone(), after)),
        };
        let snapshot = [watch(7, None), watch(8, Some(after_cursor.into()))];
        let link = |watch: &StoredPrWatch, account: &str| PrLinkRecord {
            thread_id: watch.thread_id.clone(),
            account_id: account.to_owned(),
            repo: watch.repo.clone(),
            number: watch.number,
            linked_at: Utc::now(),
            outcome: None,
        };
        for watch in &snapshot {
            journal
                .upsert_pr_link(&link(watch, "account"))
                .await
                .unwrap();
        }
        journal.replace_pr_watches(&snapshot).await.unwrap();
        let mut tx = journal.pool.begin().await.unwrap();
        insert_send_receipt_on(&mut tx, &thread, &receipt)
            .await
            .unwrap();
        tx.rollback().await.unwrap();
        let before = journal.pr_watches().await.unwrap();
        assert_eq!(before.len(), 2);
        assert!(
            before
                .iter()
                .all(|row| row.told.as_deref() == Some(before_cursor))
        );
        journal
            .record_send_receipt(&thread, &receipt)
            .await
            .unwrap();
        for replay in [false, true] {
            if replay {
                journal.replace_pr_watches(&snapshot).await.unwrap();
            }
            let rows = journal.pr_watches().await.unwrap();
            assert_eq!(rows.len(), 2);
            assert!(
                rows.iter().any(|row| row.number == 7
                    && row.told.as_deref() == Some(crate::pr_links::FINAL_NOTICE))
            );
            assert!(
                rows.iter()
                    .any(|row| row.number == 8 && row.told.as_deref() == Some(after_cursor))
            );
            // A downgraded reader sees only the live watch.
            let active: Vec<i64> = sqlx::query_scalar("SELECT number FROM daemon_pr_watches")
                .fetch_all(&journal.reader)
                .await
                .unwrap();
            assert_eq!(active, vec![8]);
            assert!(
                journal
                    .record_send_receipt(&thread, &receipt)
                    .await
                    .is_err()
            );
        }
        // Simulate an interruption on an older daemon between changing the
        // account and saving its watches. Neither kind of row is authorized.
        sqlx::query("UPDATE daemon_pr_links SET account_id='other'")
            .execute(&journal.pool)
            .await
            .unwrap();
        assert!(journal.pr_watches().await.unwrap().is_empty());
        for watch in &snapshot {
            journal
                .upsert_pr_link(&link(watch, "account"))
                .await
                .unwrap();
        }
        assert_eq!(journal.pr_watches().await.unwrap().len(), 2);
        // Changing the link alone must retire both kinds durably, even if
        // the person switches back before another snapshot is written.
        for watch in &snapshot {
            journal.upsert_pr_link(&link(watch, "other")).await.unwrap();
            journal
                .upsert_pr_link(&link(watch, "account"))
                .await
                .unwrap();
        }
        assert!(journal.pr_watches().await.unwrap().is_empty());
        journal.replace_pr_watches(&snapshot).await.unwrap();
        sqlx::query("UPDATE daemon_pr_finals SET payload='{'")
            .execute(&journal.pool)
            .await
            .unwrap();
        let healthy = journal.pr_watches().await.unwrap();
        assert_eq!(healthy.len(), 1);
        assert_eq!(healthy[0].number, 8);
        journal.replace_pr_watches(&healthy).await.unwrap();
        let saved: String = sqlx::query_scalar("SELECT payload FROM daemon_pr_finals")
            .fetch_one(&journal.pool)
            .await
            .unwrap();
        assert_eq!(saved, "{");
        journal
            .save_pr_watches(&healthy, Some((&thread, Some((&healthy[0].repo, 7)))))
            .await
            .unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM daemon_pr_finals")
                .fetch_one(&journal.pool)
                .await
                .unwrap(),
            0
        );
        journal.replace_pr_watches(&[]).await.unwrap();
        assert!(journal.pr_watches().await.unwrap().is_empty());
    }

    /// A send receipt answers for a day on the daemon's clock, then expires
    /// (ADR-093). The time is the one the caller passes, never the wall clock.
    #[tokio::test]
    async fn a_send_receipt_expires_after_its_keep_window() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_receipt");
        let at = chrono::DateTime::parse_from_rfc3339("2026-03-01T10:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let receipt = SendReceipt {
            client_message_id: "cm-1".into(),
            turn_id: TurnId::new("turn_1"),
            seq: 7,
            queued_message_id: Some(rein_protocol::QueuedMessageId::new("qm_1")),
            unrecorded: false,
            recorded_at: at,
        };
        journal
            .record_send_receipt(&thread, &receipt)
            .await
            .unwrap();

        let inside = at + SEND_RECEIPT_TTL - chrono::TimeDelta::minutes(1);
        assert_eq!(
            journal.send_receipt(&thread, "cm-1", inside).await.unwrap(),
            Some(receipt.clone()),
            "within the window the first answer is kept exactly"
        );
        let past = at + SEND_RECEIPT_TTL + chrono::TimeDelta::minutes(1);
        assert_eq!(
            journal.send_receipt(&thread, "cm-1", past).await.unwrap(),
            None,
            "past the window the receipt no longer answers"
        );

        // The first receipt for an id wins; a later one never replaces it.
        let mut later = receipt.clone();
        later.seq = 99;
        journal.record_send_receipt(&thread, &later).await.unwrap();
        assert_eq!(
            journal
                .send_receipt(&thread, "cm-1", inside)
                .await
                .unwrap()
                .map(|kept| kept.seq),
            Some(7)
        );
    }

    use super::*;
    use rein_protocol::{AgentState, ThreadSummary};

    /// SQLite virtual-machine instructions run by the measured page query.
    static PAGE_VM_STEPS: AtomicUsize = AtomicUsize::new(0);
    /// Serialises measurements: the progress handler is process-wide here.
    static PAGE_VM_STEPS_GUARD: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());

    #[tokio::test]
    async fn import_excludes_sessions_after_a_move_or_harness_change() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut thread = meta("thread_owned");
        thread.resume_id = Some("first".into());
        journal.upsert_thread(&thread).await.unwrap();
        thread.resume_id = None;
        journal.upsert_thread(&thread).await.unwrap();
        thread.resume_id = Some("second".into());
        journal.upsert_thread(&thread).await.unwrap();
        thread.harness = HarnessKind::Codex;
        journal.upsert_thread(&thread).await.unwrap();
        let owned = journal.owned_sessions().await.unwrap();
        assert_eq!(owned.len(), 3);
        assert!(owned.contains(&(HarnessKind::ClaudeCode, "first".into())));
        assert!(owned.contains(&(HarnessKind::ClaudeCode, "second".into())));
        assert!(owned.contains(&(HarnessKind::Codex, "second".into())));
    }

    fn meta(thread_id: &str) -> ThreadMeta {
        ThreadMeta {
            thread_id: ThreadId::new(thread_id),
            parent_thread_id: None,
            subagent_id: None,
            host: HostId::new("host_test"),
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            title: "first prompt".into(),
            title_source: TitleSource::Prompt,
            workspace_path: "/tmp/work".into(),
            model: "test-model".into(),
            reported_model: None,
            effort_named: Some(false),
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            advertised_models: Vec::new(),
            model_fast: Default::default(),
            worktree: None,
            created_at: Utc::now(),
            usage: Usage::default(),
            context: None,
            resume_id: None,
            agent_fingerprint: None,
            parked: None,
            pending_rewind: None,
            worktree_identity: None,
            checkout: None,
            on_pull_request: false,
            provider_turns: Default::default(),
            queued: Vec::new(),
            claimed: Vec::new(),
            imported: None,
            forked_from: None,
            handoff_pending: false,
            switch_generation: 0,
            chat: false,
            start_id: None,
            previous_harnesses: Vec::new(),
            side_chat_of: None,
            restart: Default::default(),
            group: None,
            goal: None,
            goal_controls: Vec::new(),
            instructions: Default::default(),
            moves: Default::default(),
        }
    }

    fn summary() -> ThreadSummary {
        ThreadSummary {
            computer_move: None,
            lifecycle: Default::default(),
            thread_id: ThreadId::new("th_one"),
            parent_thread_id: None,
            host: HostId::new("host_test"),
            harness: HarnessKind::ClaudeCode,
            imported_from: None,
            agent_id: None,
            title: "first prompt".into(),
            workspace_path: "/tmp/work".into(),
            project_path: None,
            forked_from: None,
            branch: Some("rein/first-prompt".into()),
            model: "test-model".into(),
            reported_model: None,
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            reasoning_efforts: Vec::new(),
            reasoning_efforts_reported: false,
            models: Vec::new(),
            fast: false,
            fast_models: None,
            fast_available: None,
            tab: rein_protocol::ThreadTab::Working,
            placed_by_user: false,
            pinned: false,
            snoozed_until: None,
            last_activity: Utc::now(),
            agent_state: AgentState::Thinking,
            usage: Usage::default(),
            ttft_ms: None,
            context_window: None,
            context_tokens: None,
            context_fill_percent: None,
            needs_attention: false,
            pending_guest_requests: 0,
            unread: false,
            resume_at: None,
            limit: None,
            rewind: Default::default(),
            file_rewind: false,
            queued_count: 0,
            queue_revision: 0,
            active_turn_id: None,
            turn_runtime_mode: None,
            provider_retry: None,
            steer: false,
            turn_controls: None,
            chat: false,
            start_id: None,
            waits: Vec::new(),
            title_generating: false,
            suggested_prompt: None,
            goal: None,
            previous_harnesses: Vec::new(),
            side_chat_of: None,
            pull_request: None,
            restart_interrupted: None,
            continue_after_restart: true,
            group: None,
        }
    }

    fn delta(thread_id: &str, text: &str) -> Event {
        Event::MessageDelta {
            thread_id: ThreadId::new(thread_id),
            turn_id: TurnId::new("turn_1"),
            item_id: "item_1".into(),
            text: text.into(),
        }
    }

    fn boundary(turn: &str) -> ProviderTurnRecord {
        ProviderTurnRecord {
            turn_id: Some(format!("provider_{turn}")),
            last_message_id: None,
            provider_session: Some("session_1".into()),
        }
    }

    async fn stored_row_turns(journal: &SqliteJournal, thread_id: &str) -> Option<String> {
        sqlx::query_scalar("SELECT provider_turns_json FROM daemon_threads WHERE thread_id = ?")
            .bind(thread_id)
            .fetch_one(&journal.pool)
            .await
            .unwrap()
    }

    /// A streamed delta changes no thread metadata, so it writes no thread row
    /// (ADR-124). Before, every append rewrote the whole row.
    #[tokio::test]
    async fn an_append_with_unchanged_metadata_writes_no_thread_row() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut one = meta("th_rows_once");
        journal
            .append(&one, &[], &[delta("th_rows_once", "a")])
            .await
            .unwrap();
        let before = journal.write_counts();
        for _ in 0..50 {
            journal
                .append(&one, &[], &[delta("th_rows_once", "b")])
                .await
                .unwrap();
        }
        let after = journal.write_counts();
        assert_eq!(after.thread_rows, before.thread_rows, "no row rewrites");
        assert_eq!(after.wire_events - before.wire_events, 50);

        // A changed field is written.
        one.title = "renamed".into();
        journal.append(&one, &[], &[]).await.unwrap();
        assert_eq!(journal.write_counts().thread_rows, after.thread_rows + 1);
        let listed = journal.list_threads().await.unwrap();
        assert_eq!(listed[0].title, "renamed");

        // Nothing changed and nothing to append: no commit at all.
        let commits = journal.write_counts().commits;
        journal.append(&one, &[], &[]).await.unwrap();
        assert_eq!(journal.write_counts().commits, commits);
    }

    /// A row changed behind the cache (a direct `UPDATE`) is rewritten in full
    /// by the next append, as it always was.
    #[tokio::test]
    async fn a_direct_update_makes_the_next_append_write_the_row() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut one = meta("th_direct");
        one.handoff_pending = true;
        journal.upsert_thread(&one).await.unwrap();
        assert!(
            journal
                .clear_handoff_pending(&one.thread_id, 0)
                .await
                .unwrap()
        );
        let rows = journal.write_counts().thread_rows;
        journal.append(&one, &[], &[]).await.unwrap();
        assert_eq!(journal.write_counts().thread_rows, rows + 1);
        assert!(journal.list_threads().await.unwrap()[0].handoff_pending);
    }

    /// Each prompt's provider ids are their own row: a new prompt writes one
    /// row, a rewind deletes the removed ones, and a restart reads them back.
    #[tokio::test]
    async fn provider_turns_are_written_one_row_per_turn_and_survive_a_restart() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite");
        let journal = SqliteJournal::connect(&path).await.unwrap();
        let mut one = meta("th_turns");
        for turn in ["t1", "t2", "t3"] {
            one.provider_turns = ProviderTurns::Accepted(TurnId::new(turn), boundary(turn));
            journal.upsert_thread(&one).await.unwrap();
        }
        one.provider_turns = ProviderTurns::Remove(vec![TurnId::new("t2")]);
        journal.upsert_thread(&one).await.unwrap();
        assert_eq!(stored_row_turns(&journal, "th_turns").await, None);
        let rows: i64 = sqlx::query_scalar("SELECT COUNT(*) FROM daemon_provider_turns")
            .fetch_one(&journal.pool)
            .await
            .unwrap();
        assert_eq!(rows, 2);
        drop(journal);

        let reopened = SqliteJournal::connect(&path).await.unwrap();
        let listed = reopened.list_threads().await.unwrap();
        assert_eq!(listed[0].provider_turns, ProviderTurns::Unchanged);
        for turn in ["t1", "t2", "t3"] {
            assert_eq!(
                reopened
                    .provider_turn(&one.thread_id, &TurnId::new(turn))
                    .await
                    .unwrap(),
                (turn != "t2").then(|| boundary(turn))
            );
        }
    }

    #[tokio::test]
    async fn cold_appends_leave_old_boundaries_alone_and_a_cut_rolls_back_or_commits_with_its_event()
     {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_turns");
        journal.upsert_thread(&one).await.unwrap();
        sqlx::query(
            "WITH RECURSIVE ids(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM ids WHERE n < 10000)
             INSERT INTO daemon_provider_turns SELECT 'th_turns', 't'||n, ? FROM ids",
        )
        .bind(serde_json::to_string(&boundary("old")).unwrap())
        .execute(&journal.pool)
        .await
        .unwrap();
        let journal = SqliteJournal::from_store(journal.store.clone())
            .await
            .unwrap();
        let loaded = journal.list_threads().await.unwrap().remove(0);
        assert_eq!(loaded.provider_turns, ProviderTurns::Unchanged);
        for operation in ["INSERT", "UPDATE", "DELETE"] {
            sqlx::query(&format!(
                "CREATE TRIGGER forbid_{operation} BEFORE {operation} ON daemon_provider_turns
                 BEGIN SELECT RAISE(ABORT, 'rewrote a boundary'); END"
            ))
            .execute(&journal.pool)
            .await
            .unwrap();
        }
        journal
            .append_sent(&loaded, &[], &[delta("th_turns", "first")], "prompt")
            .await
            .unwrap();
        journal
            .append(&loaded, &[], &[delta("th_turns", "next")])
            .await
            .unwrap();
        journal
            .append(&meta("neighbor"), &[], &[delta("neighbor", "hello")])
            .await
            .unwrap();
        sqlx::query("DROP TRIGGER forbid_DELETE")
            .execute(&journal.pool)
            .await
            .unwrap();
        let turn = TurnId::new("t5000");
        let mut cut = loaded.clone();
        cut.provider_turns = ProviderTurns::Remove(vec![turn.clone()]);
        let event = Event::ThreadRewound {
            thread_id: one.thread_id.clone(),
            before_item_id: "prompt".into(),
            files_restored: false,
            restore_id: None,
            at: Utc::now(),
        };
        sqlx::query(
            "CREATE TRIGGER refuse_cut BEFORE INSERT ON daemon_wire_events
                     BEGIN SELECT RAISE(ABORT, 'refused'); END",
        )
        .execute(&journal.pool)
        .await
        .unwrap();
        assert!(
            journal
                .append(&cut, &[], std::slice::from_ref(&event))
                .await
                .is_err()
        );
        assert_eq!(
            journal.provider_turn(&one.thread_id, &turn).await.unwrap(),
            Some(boundary("old"))
        );
        sqlx::query("DROP TRIGGER refuse_cut")
            .execute(&journal.pool)
            .await
            .unwrap();

        let pause = std::sync::Arc::new(CommitPause::default());
        *journal.after_commit.lock().unwrap() = Some(pause.clone());
        let writer = {
            let journal = journal.clone();
            tokio::spawn(async move { journal.append(&cut, &[], &[event]).await })
        };
        pause.committed.notified().await;
        writer.abort();
        let _ = writer.await;
        journal.append(&loaded, &[], &[]).await.unwrap();
        assert_eq!(
            journal.provider_turn(&one.thread_id, &turn).await.unwrap(),
            None
        );
        assert_eq!(
            journal
                .provider_turn(&one.thread_id, &TurnId::new("t4999"))
                .await
                .unwrap(),
            Some(boundary("old"))
        );
        assert!(matches!(
            journal
                .read_wire_since(&one.thread_id, 0)
                .await
                .unwrap()
                .last()
                .unwrap()
                .event,
            Event::ThreadRewound { .. }
        ));
    }

    /// An older daemon kept the map in the row. It still reads, and the
    /// thread's next write moves it into the table without losing a turn.
    #[tokio::test]
    async fn an_older_rows_provider_turns_move_to_their_table_on_the_next_write() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_legacy_turns");
        journal.upsert_thread(&one).await.unwrap();
        let legacy = BTreeMap::from([("t1", boundary("t1")), ("t2", boundary("t2"))]);
        sqlx::query("UPDATE daemon_threads SET provider_turns_json = ? WHERE thread_id = ?")
            .bind(serde_json::to_string(&legacy).unwrap())
            .bind("th_legacy_turns")
            .execute(&journal.pool)
            .await
            .unwrap();

        // A restarted daemon: nothing cached.
        let restarted = SqliteJournal::from_store(journal.store.clone())
            .await
            .unwrap();
        let mut loaded = restarted.list_threads().await.unwrap().remove(0);
        assert_eq!(
            restarted
                .provider_turn(&one.thread_id, &TurnId::new("t1"))
                .await
                .unwrap(),
            Some(boundary("t1"))
        );
        loaded.provider_turns = ProviderTurns::Accepted(TurnId::new("t3"), boundary("t3"));
        restarted.upsert_thread(&loaded).await.unwrap();
        assert_eq!(stored_row_turns(&restarted, "th_legacy_turns").await, None);
        let again = SqliteJournal::from_store(journal.store.clone())
            .await
            .unwrap();
        for turn in ["t1", "t2", "t3"] {
            assert_eq!(
                again
                    .provider_turn(&one.thread_id, &TurnId::new(turn))
                    .await
                    .unwrap(),
                Some(boundary(turn))
            );
        }
    }

    #[tokio::test]
    async fn an_unreadable_inline_map_cannot_name_a_boundary_or_block_a_send() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("legacy");
        journal.upsert_thread(&one).await.unwrap();
        sqlx::query("UPDATE daemon_threads SET provider_turns_json = '{'")
            .execute(&journal.pool)
            .await
            .unwrap();
        let restarted = SqliteJournal::from_store(journal.store.clone())
            .await
            .unwrap();
        let turn = TurnId::new("t1");
        assert_eq!(
            restarted
                .provider_turn(&one.thread_id, &turn)
                .await
                .unwrap(),
            None
        );
        restarted
            .append_sent(&one, &[], &[delta("legacy", "text")], "item")
            .await
            .unwrap();
        assert_eq!(
            restarted
                .provider_turn(&one.thread_id, &turn)
                .await
                .unwrap(),
            None
        );
    }

    fn summary_for(thread_id: &str, title: &str) -> Event {
        let mut summary = summary();
        summary.thread_id = ThreadId::new(thread_id);
        summary.title = title.into();
        Event::ThreadUpserted(summary)
    }

    #[tokio::test]
    async fn a_bad_replacement_keeps_its_older_summary_without_blocking_other_owners() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        for id in ["bad", "good"] {
            journal
                .append(
                    &meta(id),
                    &[],
                    &[summary_for(id, "first"), summary_for(id, "second")],
                )
                .await
                .unwrap();
        }
        sqlx::query("UPDATE daemon_wire_events SET event_json=? WHERE seq=(SELECT max(seq) FROM daemon_wire_events WHERE thread_id='bad')")
            .bind(r#"{"type":"thread_upserted"}"#).execute(&journal.pool).await.unwrap();
        assert_eq!(journal.compact_summaries(100, 1).await.unwrap(), 1);
        let counts:Vec<(String,i64)>=sqlx::query_as("SELECT thread_id,count(*) FROM daemon_wire_events GROUP BY thread_id ORDER BY thread_id").fetch_all(&journal.pool).await.unwrap();
        assert_eq!(counts, vec![("bad".to_owned(), 2), ("good".to_owned(), 1)]);
    }

    #[tokio::test]
    async fn held_summaries_never_fill_a_compaction_batch() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        for id in ["damaged", "parent", "healthy"] {
            journal
                .append(
                    &meta(id),
                    &[],
                    &[summary_for(id, "first"), summary_for(id, "second")],
                )
                .await
                .unwrap();
        }
        journal.set_compaction_holds(HashSet::from([
            ThreadId::new("damaged"),
            ThreadId::new("parent"),
        ]));
        assert_eq!(journal.compact_summaries(100, 1).await.unwrap(), 1);
        assert_eq!(journal.compact_summaries(100, 1).await.unwrap(), 0);
        for (id, count) in [("damaged", 2), ("parent", 2), ("healthy", 1)] {
            assert_eq!(
                journal
                    .read_wire_since(&ThreadId::new(id), 0)
                    .await
                    .unwrap()
                    .len(),
                count
            );
        }
    }

    /// Replaced summaries go; the newest summary of every thread, every other
    /// event and everything above the horizon stay (ADR-124).
    #[tokio::test]
    async fn compaction_removes_only_replaced_summaries_below_the_horizon() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let (one, two) = (meta("th_compact_one"), meta("th_compact_two"));
        for round in 0..5 {
            journal
                .append(
                    &one,
                    &[],
                    &[
                        delta("th_compact_one", &format!("text {round} ")),
                        summary_for("th_compact_one", &format!("one {round}")),
                    ],
                )
                .await
                .unwrap();
        }
        journal
            .append(&two, &[], &[summary_for("th_compact_two", "two")])
            .await
            .unwrap();
        let horizon = journal.head().await.unwrap();
        journal
            .append(&one, &[], &[summary_for("th_compact_one", "one late")])
            .await
            .unwrap();
        journal
            .append(&one, &[], &[summary_for("th_compact_one", "one latest")])
            .await
            .unwrap();
        let head = journal.head().await.unwrap();

        // In batches: the first takes two, the rest the remaining three.
        assert_eq!(journal.compact_summaries(horizon, 2).await.unwrap(), 2);
        assert_eq!(journal.compact_summaries(horizon, 100).await.unwrap(), 3);
        assert_eq!(journal.compact_summaries(horizon, 100).await.unwrap(), 0);
        assert_eq!(journal.write_counts().pruned_wire_events, 5);
        assert_eq!(journal.head().await.unwrap(), head, "the head never moves");

        let one_events = journal
            .read_wire_since(&ThreadId::new("th_compact_one"), 0)
            .await
            .unwrap();
        let text: String = one_events
            .iter()
            .filter_map(|wire| match &wire.event {
                Event::MessageDelta { text, .. } => Some(text.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(
            text, "text 0 text 1 text 2 text 3 text 4 ",
            "no text is lost"
        );
        let titles: Vec<&str> = one_events
            .iter()
            .filter_map(|wire| match &wire.event {
                Event::ThreadUpserted(summary) => Some(summary.title.as_str()),
                _ => None,
            })
            .collect();
        // Above the horizon both stay, even though "one late" is replaced.
        assert_eq!(titles, vec!["one late", "one latest"]);
        let two_events = journal
            .read_wire_since(&ThreadId::new("th_compact_two"), 0)
            .await
            .unwrap();
        assert_eq!(two_events.len(), 1, "a thread's only summary stays");

        // A replay from any cursor still ends at each thread's newest summary.
        let replay = journal.read_wire_since_global(0).await.unwrap();
        let last_one = replay.iter().rev().find_map(|wire| match &wire.event {
            Event::ThreadUpserted(summary) if summary.thread_id.as_str() == "th_compact_one" => {
                Some(summary.title.clone())
            }
            _ => None,
        });
        assert_eq!(last_one.as_deref(), Some("one latest"));
    }

    /// The compaction walk reads summaries through their partial index, not
    /// every streamed delta in the table.
    #[tokio::test]
    async fn compaction_walks_the_summary_index() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        journal.ensure_summary_index().await.unwrap();
        let rows = sqlx::query(&format!("EXPLAIN QUERY PLAN {REPLACED_SUMMARIES}"))
            .bind(10_i64)
            .bind(5_i64)
            .bind("[]")
            .fetch_all(&journal.pool)
            .await
            .unwrap();
        let details: Vec<String> = rows
            .iter()
            .map(|row| row.try_get::<String, _>("detail").unwrap())
            .collect();
        assert!(
            details
                .iter()
                .filter(|detail| detail.starts_with("SCAN") || detail.starts_with("SEARCH"))
                .all(|detail| detail.contains("idx_daemon_wire_events_summaries")
                    || detail.contains("json_each")),
            "only the summary index and the protected id list are walked: {details:?}"
        );
        assert!(
            details
                .iter()
                .filter(|detail| detail.contains("idx_daemon_wire_events_summaries"))
                .count()
                >= 2,
            "{details:?}"
        );
    }

    /// One turn of a synthetic long thread (ADR-229): a prompt, a reply
    /// streamed in `deltas` chunks around a tool call, its completion, and
    /// the turn's end. `reply_id` lets a test reuse an item id across turns.
    fn long_turn(thread: &ThreadId, turn: usize, deltas: usize, reply_id: &str) -> Vec<Event> {
        let turn_id = TurnId::new(format!("turn_{turn}"));
        let started_at = Utc::now();
        let mut events = vec![
            Event::ItemCompleted {
                thread_id: thread.clone(),
                turn_id: turn_id.clone(),
                item: Item::Message {
                    item_id: format!("prompt_{turn}"),
                    role: rein_protocol::MessageRole::User,
                    text: format!("question {turn}"),
                    attachments: Vec::new(),
                },
                at: None,
            },
            Event::TurnStarted {
                thread_id: thread.clone(),
                turn_id: turn_id.clone(),
                started_at,
                harness: None,
            },
        ];
        let mut text = String::new();
        for index in 0..deltas {
            let chunk = format!("word{index} ");
            text.push_str(&chunk);
            events.push(Event::MessageDelta {
                thread_id: thread.clone(),
                turn_id: turn_id.clone(),
                item_id: reply_id.to_owned(),
                text: chunk,
            });
            if index == deltas / 2 {
                events.push(Event::ToolCall {
                    thread_id: thread.clone(),
                    turn_id: turn_id.clone(),
                    tool_call: rein_protocol::ToolCall {
                        tool_call_id: format!("call_{turn}"),
                        name: "Bash".into(),
                        status: rein_protocol::ToolCallStatus::Completed,
                        summary: "ls".into(),
                        input: None,
                        output: Some("a.txt".into()),
                        started_at,
                        completed_at: Some(started_at),
                        stats: None,
                        is_command: None,
                        mcp_app: None,
                    },
                });
            }
        }
        events.push(Event::ItemCompleted {
            thread_id: thread.clone(),
            turn_id: turn_id.clone(),
            item: Item::Message {
                item_id: reply_id.to_owned(),
                role: rein_protocol::MessageRole::Assistant,
                text,
                attachments: Vec::new(),
            },
            at: None,
        });
        events.push(Event::TurnCompleted {
            thread_id: thread.clone(),
            turn_id,
            usage: Usage::default(),
            status: rein_protocol::TurnStatus::Completed,
            changes: None,
            goal_continues: false,
        });
        events
    }

    #[tokio::test]
    async fn narrow_fork_and_edit_reads_match_replay_across_steers_cuts_and_late_updates() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_prefix");
        let row = meta("th_prefix");
        let first = long_turn(&thread, 0, 4, "first");
        journal.append(&row, &[], &first[..2]).await.unwrap();
        let steer = Event::ItemCompleted {
            thread_id: thread.clone(),
            turn_id: TurnId::new("turn_0"),
            item: Item::Message {
                role: rein_protocol::MessageRole::User,
                item_id: "steer".into(),
                text: "one more thing".into(),
                attachments: vec![],
            },
            at: None,
        };
        journal
            .append_steer(&row, &[], &[steer], "steer")
            .await
            .unwrap();
        let mut rest = first[2..].to_vec();
        for turn in 1..=40 {
            rest.extend(long_turn(&thread, turn, 4, &format!("reply_{turn}")));
        }
        rest.push(Event::ThreadRewound {
            thread_id: thread.clone(),
            before_item_id: "prompt_2".into(),
            files_restored: false,
            restore_id: None,
            at: Utc::now(),
        });
        rest.extend(long_turn(&thread, 41, 4, "last"));
        for turn in [0, 2] {
            let mut update = long_turn(&thread, turn, 2, "unused")
                .into_iter()
                .find(|e| matches!(e, Event::ToolCall { .. }))
                .unwrap();
            if let Event::ToolCall { tool_call, .. } = &mut update {
                tool_call.output = Some("late update".into());
            }
            rest.push(update);
        }
        journal.append(&row, &[], &rest).await.unwrap();
        let full = journal.read_journaled_turns(&thread).await.unwrap();
        assert_eq!(full.len(), 3);
        assert_eq!(full[0].steers, ["steer"]);
        let events = journal.read_wire_since(&thread, 0).await.unwrap();
        let prompts = crate::rewind::live_prompts(&events);
        let reads = journal.whole_thread_reads();
        for mixed in [false, true] {
            if mixed {
                sqlx::query("DELETE FROM daemon_event_headers WHERE seq % 2 = 0")
                    .execute(&journal.pool)
                    .await
                    .unwrap();
            }
            let through = TurnRead::Through(&full[0].turn_id);
            let prefix = journal.read_turns_for(&thread, through).await.unwrap();
            assert_eq!(prefix[..1], full[..1]);
            assert_eq!(prefix.len(), full.len());
            let rows = journal.turn_rows(&thread, through).await.unwrap();
            assert!(
                rows.iter()
                    .filter(|row| row
                        .try_get::<Option<String>, _>("event_json")
                        .unwrap()
                        .is_none())
                    .count()
                    >= 40 * 4
            );
            let outline = journal
                .read_turns_for(&thread, TurnRead::Outline)
                .await
                .unwrap();
            assert_eq!(outline.len(), full.len());
            for (turn, expected) in outline.iter().zip(&full) {
                assert_eq!(turn.turn_id, expected.turn_id);
                assert_eq!(turn.forkable(), expected.forkable());
            }
            for (i, prompt) in prompts.iter().enumerate() {
                let cut = journal
                    .rewind_cut(&thread, &prompt.item_id)
                    .await
                    .unwrap()
                    .unwrap();
                assert_eq!(&cut.target, prompt);
                assert_eq!(cut.removed, crate::rewind::removed_turns(&prompts, i));
            }
            assert!(
                journal
                    .rewind_cut(&thread, "prompt_2")
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(
                journal
                    .prompt_was_removed(&thread, &TurnId::new("turn_2"))
                    .await
                    .unwrap()
            );
            assert!(
                !journal
                    .prompt_was_removed(&thread, &full[0].turn_id)
                    .await
                    .unwrap()
            );
        }
        assert_eq!(journal.whole_thread_reads(), reads);
    }

    /// The streamed deltas of `item_id` in `turn` the journal still holds.
    async fn deltas_left(
        journal: &SqliteJournal,
        thread: &ThreadId,
        turn: &str,
        item_id: &str,
    ) -> usize {
        journal
            .read_wire_since(thread, 0)
            .await
            .unwrap()
            .iter()
            .filter(|wire| {
                matches!(&wire.event, Event::MessageDelta { turn_id, item_id: id, .. }
                    if turn_id.as_str() == turn && id == item_id)
            })
            .count()
    }

    async fn compact_all_deltas(journal: &SqliteJournal, through: u64, limit: usize) -> u64 {
        let mut removed = 0;
        loop {
            let batch = journal.compact_deltas(through, limit).await.unwrap();
            removed += batch.removed;
            if !batch.more {
                return removed;
            }
        }
    }

    #[tokio::test]
    async fn an_unreadable_completion_never_replaces_the_streamed_text() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let id = ThreadId::new("damaged");
        journal
            .append(&meta("damaged"), &[], &long_turn(&id, 1, 4, "reply"))
            .await
            .unwrap();
        sqlx::query("UPDATE daemon_wire_events SET event_json=json_set(event_json,'$.item.role','invalid') WHERE json_extract(event_json,'$.item.item_id')='reply'").execute(&journal.pool).await.unwrap();
        assert!(journal.read_wire_since(&id, 0).await.is_err());
        assert_eq!(
            compact_all_deltas(&journal, journal.head().await.unwrap(), 1).await,
            0
        );
    }

    #[tokio::test]
    async fn protected_deltas_survive_while_the_cursor_advances() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        for name in ["held", "working"] {
            let thread = ThreadId::new(name);
            journal
                .append(&meta(name), &[], &long_turn(&thread, 1, 4, "reply"))
                .await
                .unwrap();
        }
        journal.set_compaction_holds(HashSet::from([ThreadId::new("held")]));
        let head = journal.head().await.unwrap();
        assert_eq!(compact_all_deltas(&journal, head, 1).await, 3);
        assert_eq!(
            deltas_left(&journal, &ThreadId::new("held"), "turn_1", "reply").await,
            4
        );
        assert_eq!(
            deltas_left(&journal, &ThreadId::new("working"), "turn_1", "reply").await,
            1
        );
    }

    #[tokio::test]
    async fn discovery_recall_and_links_can_read_while_the_writer_is_held() {
        use crate::thread_recall::{Query, ThreadRecall};

        let dir = tempfile::tempdir().unwrap();
        let journal = SqliteJournal::connect(dir.path().join("readers.db"))
            .await
            .unwrap();
        let thread = ThreadId::new("th_read");
        let seqs = journal
            .append_wire(&thread, &long_turn(&thread, 1, 5, "answer"))
            .await
            .unwrap();
        let recall =
            ThreadRecall::with_reader(journal.pool.clone(), journal.sql_reader().unwrap().clone());
        recall.enable().await.unwrap();
        recall.catch_up(&thread, 2).await.unwrap();
        journal.prepare_delta_compaction().await.unwrap();
        let _held = journal.hold_writer().await;
        tokio::time::timeout(std::time::Duration::from_secs(5), async {
            assert!(journal.all_pr_links().await.unwrap().is_empty());
            assert!(recall.entry_at(seqs[0]).await.unwrap().is_some());
            assert!(
                !recall
                    .search(&[thread], &Query::parse("question").unwrap(), None, 1)
                    .await
                    .unwrap()
                    .is_empty()
            );
            let mut reader = journal.reader.acquire().await.unwrap();
            assert_eq!(
                completed_messages(&mut reader, 0, i64::MAX, 10)
                    .await
                    .unwrap()
                    .len(),
                2
            );
        })
        .await
        .expect("a read queued on the writer");
        recall.disable();
    }

    #[tokio::test]
    async fn delta_deletes_and_cursor_roll_back_together_and_compactors_share_the_walk() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_compete");
        journal
            .append_wire(&thread, &long_turn(&thread, 1, 7, "answer"))
            .await
            .unwrap();
        journal.prepare_delta_compaction().await.unwrap();
        {
            let mut tx = journal.pool.begin_with("BEGIN IMMEDIATE").await.unwrap();
            let rows = completed_messages(&mut tx, 0, i64::MAX, 10).await.unwrap();
            assert_eq!(
                compact_deltas_on(&HashSet::new(), &mut tx, 0, rows, 10)
                    .await
                    .unwrap()
                    .removed,
                6
            );
            // Dropped like a cancelled task, before commit.
        }
        assert_eq!(deltas_left(&journal, &thread, "turn_1", "answer").await, 7);
        let (left, right) = tokio::join!(
            compact_all_deltas(&journal, u64::MAX, 1),
            compact_all_deltas(&journal, u64::MAX, 1),
        );
        assert_eq!(left + right, 6);
        assert_eq!(deltas_left(&journal, &thread, "turn_1", "answer").await, 1);
    }

    /// A settled reply keeps one delta and its completed text; the rebuilt
    /// transcript is identical, and a reply that never finished or finished
    /// with no text keeps every delta (ADR-229).
    #[tokio::test]
    async fn compacting_deltas_keeps_every_transcript_and_one_delta_per_reply() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_fold");
        let meta = meta("th_fold");
        for turn in 0..20 {
            journal
                .append(
                    &meta,
                    &[],
                    &long_turn(&thread, turn, 10, &format!("reply_{turn}")),
                )
                .await
                .unwrap();
        }
        // A reply cut off before its completion, and one whose completion
        // carries no text (handoff then reads the deltas).
        let mut cut = long_turn(&thread, 20, 10, "reply_20");
        cut.truncate(cut.len() - 2);
        let mut empty = long_turn(&thread, 21, 10, "reply_21");
        let at = empty.len() - 2;
        if let Event::ItemCompleted {
            item: Item::Message { text, .. },
            ..
        } = &mut empty[at]
        {
            text.clear();
        }
        journal.append(&meta, &[], &cut).await.unwrap();
        journal.append(&meta, &[], &empty).await.unwrap();

        let before = journal.read_journaled_turns(&thread).await.unwrap();
        let head = journal.head().await.unwrap();
        assert_eq!(compact_all_deltas(&journal, head, 7).await, 20 * 9);
        assert_eq!(journal.write_counts().pruned_wire_events, 20 * 9);
        assert_eq!(journal.read_journaled_turns(&thread).await.unwrap(), before);
        assert_eq!(journal.head().await.unwrap(), head, "the head never moves");
        for turn in 0..20 {
            let reply = format!("reply_{turn}");
            assert_eq!(
                deltas_left(&journal, &thread, &format!("turn_{turn}"), &reply).await,
                1
            );
        }
        assert_eq!(
            deltas_left(&journal, &thread, "turn_20", "reply_20").await,
            10
        );
        assert_eq!(
            deltas_left(&journal, &thread, "turn_21", "reply_21").await,
            10
        );
        // The cursor remembers the walk: nothing is read twice.
        assert_eq!(
            journal.compact_deltas(head, 7).await.unwrap(),
            DeltaCompaction::default()
        );
    }

    /// Replies above the horizon wait for a later pass, which resumes where
    /// the last one stopped; an item id a provider reuses in another turn
    /// keeps that turn's first delta (ADR-229).
    #[tokio::test]
    async fn compacting_deltas_waits_for_the_horizon_and_keeps_reused_ids_apart() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_reuse");
        let meta = meta("th_reuse");
        journal
            .append(&meta, &[], &long_turn(&thread, 0, 6, "msg"))
            .await
            .unwrap();
        let horizon = journal.head().await.unwrap();
        journal
            .append(&meta, &[], &long_turn(&thread, 1, 6, "msg"))
            .await
            .unwrap();
        let before = journal.read_journaled_turns(&thread).await.unwrap();

        assert_eq!(compact_all_deltas(&journal, horizon, 100).await, 5);
        assert_eq!(deltas_left(&journal, &thread, "turn_0", "msg").await, 1);
        assert_eq!(
            deltas_left(&journal, &thread, "turn_1", "msg").await,
            6,
            "above the horizon"
        );

        let head = journal.head().await.unwrap();
        assert_eq!(compact_all_deltas(&journal, head, 100).await, 5);
        assert_eq!(deltas_left(&journal, &thread, "turn_0", "msg").await, 1);
        assert_eq!(deltas_left(&journal, &thread, "turn_1", "msg").await, 1);
        assert_eq!(journal.read_journaled_turns(&thread).await.unwrap(), before);
    }

    /// Feeds `rows` (oldest first) to a [`TailScan`] newest first.
    fn scan(rows: &[(u64, &str, Option<&str>, Option<u64>)], turns: usize) -> Option<u64> {
        scan_below(rows, turns, None)
    }

    /// [`scan`] with a floor the cut must lie below.
    fn scan_below(
        rows: &[(u64, &str, Option<&str>, Option<u64>)],
        turns: usize,
        floor: Option<u64>,
    ) -> Option<u64> {
        let mut scan = TailScan::new(turns, floor);
        for (seq, kind, turn, rewound) in rows.iter().rev() {
            if let Some(cut) = scan.row(*seq, kind, *turn, *rewound) {
                return Some(cut);
            }
        }
        scan.finish()
    }

    /// Rows of `count` turns run one after the other, from `first` on.
    fn plain_turns(
        first: u64,
        count: usize,
    ) -> Vec<(u64, &'static str, Option<&'static str>, Option<u64>)> {
        const IDS: [&str; 6] = ["t0", "t1", "t2", "t3", "t4", "t5"];
        let mut rows = Vec::new();
        let mut seq = first;
        for turn in IDS.iter().take(count) {
            for kind in [
                "item_completed",
                "turn_started",
                "message_delta",
                "turn_completed",
            ] {
                rows.push((seq, kind, Some(*turn), None));
                seq += 1;
            }
            rows.push((seq, "thread_upserted", None, None));
            seq += 1;
        }
        rows
    }

    /// The tail starts just after the completion before its newest turns,
    /// and a thread with no more turns than asked is read whole (ADR-229).
    #[test]
    fn a_tail_cut_lands_after_a_quiet_completion() {
        let rows = plain_turns(1, 5);
        // Each turn is five rows: t3 starts at 16, after t2's end at 14 and
        // its summary at 15.
        assert_eq!(scan(&rows, 2), Some(14));
        assert_eq!(scan(&rows, 4), Some(4));
        assert_eq!(scan(&rows, 5), None, "the whole thread");
        assert_eq!(scan(&rows, 9), None);
    }

    /// A prompt queued while an earlier turn ran was journaled inside that
    /// run: the cut moves below the run, so the prompt stays with its turn.
    #[test]
    fn a_tail_cut_keeps_a_queued_prompt_with_its_turn() {
        let rows = [
            (1, "item_completed", Some("v"), None),
            (2, "turn_started", Some("v"), None),
            (3, "turn_completed", Some("v"), None),
            (4, "item_completed", Some("w"), None),
            (5, "turn_started", Some("w"), None),
            (6, "item_completed", Some("x"), None), // x queued behind w
            (7, "message_delta", Some("w"), None),
            (8, "turn_completed", Some("w"), None),
            (9, "turn_started", Some("x"), None),
            (10, "turn_completed", Some("x"), None),
        ];
        assert_eq!(scan(&rows, 1), Some(3), "w comes along with x");
        // A late row of a settled turn after the cut does the same.
        let late = [
            (1, "item_completed", Some("v"), None),
            (2, "turn_started", Some("v"), None),
            (3, "turn_completed", Some("v"), None),
            (4, "item_completed", Some("w"), None),
            (5, "turn_started", Some("w"), None),
            (6, "turn_completed", Some("w"), None),
            (7, "item_completed", Some("x"), None),
            (8, "turn_started", Some("x"), None),
            (9, "item_completed", Some("w"), None), // a late steer of w
            (10, "turn_completed", Some("x"), None),
        ];
        assert_eq!(scan(&late, 1), Some(3));
    }

    /// A rewind in the tail finds the message it removed in the tail too,
    /// or the turns it cut would come back with an older page.
    #[test]
    fn a_tail_cut_goes_below_the_message_a_rewind_removed() {
        let mut rows = plain_turns(1, 4);
        // Rewound to t1's prompt (seq 6), then t4 ran.
        rows.push((21, "thread_rewound", None, Some(6)));
        for (offset, kind) in ["item_completed", "turn_started", "turn_completed"]
            .iter()
            .enumerate()
        {
            rows.push((22 + offset as u64, kind, Some("t9"), None));
        }
        assert_eq!(scan(&rows, 1), Some(4), "the cut is before t1's prompt");
    }

    /// Turns a rewind removed do not count towards the tail: rewound to t3's
    /// prompt with nothing run since, a two-turn tail still holds t1 and t2
    /// (and the removed turns, for the rewind to cut), never only removed
    /// turns that leave the reader an empty thread.
    #[test]
    fn a_tail_cut_counts_only_turns_a_rewind_left_standing() {
        let mut rows = plain_turns(1, 6);
        // t3's prompt is seq 16; the rewind comes after t5 (seq 30).
        rows.push((31, "thread_rewound", None, Some(16)));
        assert_eq!(scan(&rows, 2), Some(4), "t1 and t2 stand in the tail");
        assert_eq!(scan(&rows, 3), None, "the whole thread");
        // A turn run after the rewind counts.
        for (offset, kind) in ["item_completed", "turn_started", "turn_completed"]
            .iter()
            .enumerate()
        {
            rows.push((32 + offset as u64, kind, Some("t9"), None));
        }
        assert_eq!(scan(&rows, 2), Some(9), "t2 and t9 stand in the tail");
    }

    /// A limit or error notice written after its turn settled belongs to
    /// that turn: the cut never lands between them, or the tail would start
    /// with a notice that has no turn to sit in.
    #[test]
    fn a_tail_cut_keeps_a_trailing_notice_with_its_turn() {
        let mut rows = plain_turns(1, 3);
        rows.push((16, "system_notice", None, None));
        assert_eq!(scan(&rows, 1), Some(9), "t2 comes along with its notice");
        let mut rows = plain_turns(1, 3);
        rows.push((16, "usage_limit_hit", None, None));
        assert_eq!(scan(&rows, 1), Some(9), "t2 comes along with its limit");
        let mut rows = plain_turns(1, 3);
        rows.push((16, "error", None, None));
        rows.push((17, "usage_limit_hit", None, None));
        assert_eq!(scan(&rows, 1), Some(9));
        // A notice inside a running turn changes nothing.
        let rows = [
            (1, "item_completed", Some("v"), None),
            (2, "turn_started", Some("v"), None),
            (3, "turn_completed", Some("v"), None),
            (4, "item_completed", Some("w"), None),
            (5, "turn_started", Some("w"), None),
            (6, "error", None, None),
            (7, "turn_completed", Some("w"), None),
        ];
        assert_eq!(scan(&rows, 1), Some(3));
    }

    /// With a floor (a card still waiting), the cut lies below it, however
    /// few turns that leaves out.
    #[test]
    fn a_tail_cut_reaches_below_its_floor() {
        let rows = plain_turns(1, 5);
        assert_eq!(scan_below(&rows, 1, None), Some(19));
        // A card asked in t1 (rows 6..=10).
        assert_eq!(scan_below(&rows, 1, Some(8)), Some(4));
        assert_eq!(scan_below(&rows, 1, Some(3)), None, "the whole thread");
    }

    /// Reads a thread's events from `cut` to `before` in pages of `limit`.
    async fn window_pages(
        journal: &SqliteJournal,
        thread: &ThreadId,
        after: u64,
        before: Option<u64>,
        limit: usize,
    ) -> Vec<WireEvent> {
        let mut events = Vec::new();
        let mut after = after;
        loop {
            let page = journal
                .read_window(thread, after, before, Some((limit, usize::MAX)), false)
                .await
                .unwrap();
            events.extend(page.events);
            after = page.through.unwrap_or(after);
            if !page.more {
                return events;
            }
        }
    }

    /// A tail-first read returns the newest turns, and paging back with
    /// `before` returns exactly the rest: nothing twice, nothing missed,
    /// whatever the page size (ADR-229).
    #[tokio::test]
    async fn a_tail_read_starts_at_the_newest_turns_and_pages_back_without_gaps() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_tail");
        let other = ThreadId::new("th_other");
        for turn in 0..10 {
            journal
                .append(
                    &meta("th_tail"),
                    &[],
                    &long_turn(&thread, turn, 4, &format!("r{turn}")),
                )
                .await
                .unwrap();
            journal
                .append(&meta("th_other"), &[], &long_turn(&other, turn, 2, "o"))
                .await
                .unwrap();
        }
        // An upgrade with half its rows still unconverted. Both the
        // fallback and a completed backfill must find the same cut.
        let original = journal.tail_cut(&thread, 0, None, 3, None).await.unwrap();
        sqlx::query("DELETE FROM daemon_event_headers WHERE seq % 2 = 0")
            .execute(&journal.pool)
            .await
            .unwrap();
        sqlx::query("DELETE FROM daemon_journal_meta WHERE key = 'headers_remaining'")
            .execute(&journal.pool)
            .await
            .unwrap();
        journal.ensure_headers().await.unwrap();
        let missing = || async {
            sqlx::query_scalar::<_, i64>(
                "SELECT COUNT(*) FROM daemon_wire_events e
                LEFT JOIN daemon_event_headers h ON h.seq = e.seq WHERE h.seq IS NULL",
            )
            .fetch_one(&journal.pool)
            .await
            .unwrap()
        };
        assert!(missing().await > 0, "opening didn't backfill");
        assert_eq!(
            original,
            journal.tail_cut(&thread, 0, None, 3, None).await.unwrap()
        );
        while journal.backfill_event_headers().await.unwrap() {}
        assert_eq!(missing().await, 0);
        assert_eq!(
            original,
            journal.tail_cut(&thread, 0, None, 3, None).await.unwrap()
        );
        let whole = journal.read_wire_since(&thread, 0).await.unwrap();
        let turns_of = |events: &[WireEvent]| -> Vec<String> {
            let mut turns: Vec<String> = Vec::new();
            for wire in events {
                if let Event::TurnStarted { turn_id, .. } = &wire.event {
                    turns.push(turn_id.as_str().to_owned());
                }
            }
            turns
        };

        let cut = journal
            .tail_cut(&thread, 0, None, 3, None)
            .await
            .unwrap()
            .expect("a cut");
        let tail = window_pages(&journal, &thread, cut, None, 4).await;
        assert_eq!(turns_of(&tail), ["turn_7", "turn_8", "turn_9"]);
        assert!(
            matches!(
                &tail[0].event,
                Event::ItemCompleted {
                    item: Item::Message {
                        role: rein_protocol::MessageRole::User,
                        ..
                    },
                    ..
                }
            ),
            "the tail starts at a prompt"
        );

        let older_cut = journal
            .tail_cut(&thread, 0, Some(cut + 1), 3, None)
            .await
            .unwrap()
            .expect("an older cut");
        let older = window_pages(&journal, &thread, older_cut, Some(cut + 1), 3).await;
        assert_eq!(turns_of(&older), ["turn_4", "turn_5", "turn_6"]);
        assert!(older.iter().all(|wire| wire.seq <= cut));

        assert_eq!(
            journal
                .tail_cut(&thread, 0, Some(older_cut + 1), 6, None)
                .await
                .unwrap(),
            None
        );
        let oldest = window_pages(&journal, &thread, 0, Some(older_cut + 1), 7).await;
        assert_eq!(turns_of(&oldest), ["turn_0", "turn_1", "turn_2", "turn_3"]);

        let mut joined = oldest;
        joined.extend(older);
        joined.extend(tail);
        assert_eq!(joined, whole, "the pages join into the whole thread");

        // A whole window (no limits) agrees with the pages.
        let page = journal
            .read_window(&thread, older_cut, Some(cut + 1), None, false)
            .await
            .unwrap();
        assert!(!page.more);
        assert_eq!(turns_of(&page.events), ["turn_4", "turn_5", "turn_6"]);
    }

    /// Only the guest messages still waiting are carried with a tail.
    #[tokio::test]
    async fn waiting_guest_requests_below_a_cut_are_found() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_guest");
        let asked = |id: &str| Event::GuestRequested {
            thread_id: thread.clone(),
            request: rein_protocol::GuestRequest {
                request_id: id.into(),
                thread_id: thread.clone(),
                text: format!("guest {id}"),
                attachments: Vec::new(),
                created_at: Utc::now(),
            },
        };
        journal
            .append(
                &meta("th_guest"),
                &[],
                &[
                    asked("g_waiting"),
                    asked("g_sent"),
                    Event::GuestRequestResolved {
                        thread_id: thread.clone(),
                        request_id: "g_sent".into(),
                        sent: true,
                    },
                ],
            )
            .await
            .unwrap();
        let head = journal.head().await.unwrap();
        // One the state still counts although its answer is journaled, and one
        // the journal never saw, are not carried.
        let ids = ["g_waiting", "g_sent", "g_unknown"].map(String::from);
        let waiting = journal
            .unresolved_guest_requests(&thread, head + 1, &ids)
            .await
            .unwrap();
        assert_eq!(waiting.len(), 1);
        assert!(
            matches!(&waiting[0].event, Event::GuestRequested { request, .. } if request.request_id == "g_waiting")
        );
        assert!(
            journal
                .unresolved_guest_requests(&thread, waiting[0].seq, &ids)
                .await
                .unwrap()
                .is_empty()
        );
    }

    /// The first card still waiting is found by its id, an approval or a
    /// secret card alike, and only in its own thread (ADR-229).
    #[tokio::test]
    async fn the_first_open_wait_is_found_by_id() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_waits");
        let other = ThreadId::new("th_elsewhere");
        let asked = |thread: &ThreadId, id: &str| Event::ApprovalRequested {
            thread_id: thread.clone(),
            turn_id: TurnId::new("turn_0"),
            approval_id: id.into(),
            subagent_id: None,
            native_subagent: None,
            questions: Vec::new(),
            kind: rein_protocol::ApprovalKind::Command,
            prompt: "allow?".into(),
            options: Vec::new(),
        };
        let now = Utc::now();
        let card = Event::SecretRequested {
            thread_id: thread.clone(),
            turn_id: TurnId::new("turn_1"),
            request: rein_protocol::SecretRequest {
                request_id: "sr_1".into(),
                label: "token".into(),
                reason: "to push".into(),
                url: None,
                fields: Vec::new(),
                delivery: rein_protocol::SecretDelivery::File,
                created_at: now,
                expires_at: now,
                asked_in: Some(ThreadId::new("th_child")),
            },
        };
        journal
            .append(&meta("th_elsewhere"), &[], &[asked(&other, "a_open")])
            .await
            .unwrap();
        let seqs = journal
            .append(
                &meta("th_waits"),
                &[],
                &[asked(&thread, "a_done"), card, asked(&thread, "a_open")],
            )
            .await
            .unwrap();
        let open = |approvals: &[&str], secrets: &[&str]| {
            let approvals: Vec<String> = approvals.iter().map(|id| id.to_string()).collect();
            let secrets: Vec<String> = secrets.iter().map(|id| id.to_string()).collect();
            let journal = &journal;
            let thread = &thread;
            async move {
                journal
                    .first_open_wait(thread, &approvals, &secrets)
                    .await
                    .unwrap()
            }
        };
        assert_eq!(open(&[], &[]).await, None);
        assert_eq!(open(&["a_open"], &[]).await, Some(seqs[2]));
        assert_eq!(open(&["a_open"], &["sr_1"]).await, Some(seqs[1]));
        assert_eq!(open(&["missing"], &[]).await, None);
    }

    /// One delta batch stops once it has removed its row budget, so the
    /// writer is never held for long, and the next batch goes on from there
    /// without skipping a reply (ADR-229).
    #[tokio::test]
    async fn a_delta_batch_stops_at_its_row_budget() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_budget");
        // Each reply removes one row fewer than it streamed.
        let per_reply = (DELTA_COMPACTION_ROWS / 3 + 2) as usize;
        for turn in 0..4 {
            journal
                .append(
                    &meta("th_budget"),
                    &[],
                    &long_turn(&thread, turn, per_reply, &format!("reply_{turn}")),
                )
                .await
                .unwrap();
        }
        let before = journal.read_journaled_turns(&thread).await.unwrap();
        let head = journal.head().await.unwrap();
        // Each turn's prompt is a completed message too, with no deltas.
        let first = journal.compact_deltas(head, 200).await.unwrap();
        assert_eq!(first.walked, 6, "the third reply crosses the budget");
        assert!(first.more);
        assert!(first.removed >= DELTA_COMPACTION_ROWS);
        let second = journal.compact_deltas(head, 200).await.unwrap();
        assert_eq!(second.walked, 2);
        assert!(!second.more);
        for turn in 0..4 {
            assert_eq!(
                deltas_left(
                    &journal,
                    &thread,
                    &format!("turn_{turn}"),
                    &format!("reply_{turn}")
                )
                .await,
                1
            );
        }
        assert_eq!(journal.read_journaled_turns(&thread).await.unwrap(), before);
    }

    /// Reads a thread the way a relay client does, in framed pages of the
    /// server's size (256 KiB, 4096 events), and returns (bytes, pages).
    async fn framed_read(
        journal: &SqliteJournal,
        thread: &ThreadId,
        after: u64,
        before: Option<u64>,
    ) -> (usize, usize) {
        let (mut bytes, mut pages, mut after) = (0, 0, after);
        loop {
            let page = journal
                .read_window(thread, after, before, Some((4096, 256 * 1024)), true)
                .await
                .unwrap();
            pages += 1;
            bytes += page
                .events
                .iter()
                .map(|wire| serde_json::to_string(&wire.event).unwrap().len())
                .sum::<usize>();
            after = page.through.unwrap_or(after);
            if !page.more {
                return (bytes, pages);
            }
        }
    }

    /// The before/after numbers for ADR-229: a 2,000-turn thread opened
    /// whole as before, and opened at its newest 20 turns after compaction.
    /// Run with `cargo test -p rein-daemon --lib measure_long_thread_open
    /// -- --ignored --nocapture`.
    #[tokio::test]
    #[ignore = "a measurement, not a check"]
    async fn measure_long_thread_open() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("th_measure");
        let meta = meta("th_measure");
        for turn in 0..2_000 {
            journal
                .append(
                    &meta,
                    &[],
                    &long_turn(&thread, turn, 60, &format!("r{turn}")),
                )
                .await
                .unwrap();
        }
        let started = std::time::Instant::now();
        let (before_bytes, before_pages) = framed_read(&journal, &thread, 0, None).await;
        let before_time = started.elapsed();

        let head = journal.head().await.unwrap();
        let compacting = std::time::Instant::now();
        let mut removed = 0;
        loop {
            let batch = journal.compact_deltas(head, 200).await.unwrap();
            removed += batch.removed;
            if !batch.more {
                break;
            }
        }
        let compact_time = compacting.elapsed();
        let (whole_bytes, whole_pages) = framed_read(&journal, &thread, 0, None).await;

        let started = std::time::Instant::now();
        let cut = journal
            .tail_cut(&thread, 0, None, 20, None)
            .await
            .unwrap()
            .expect("a cut");
        let (tail_bytes, tail_pages) = framed_read(&journal, &thread, cut, None).await;
        let tail_time = started.elapsed();
        println!(
            "2000 turns x 60 deltas: before {before_bytes} B in {before_pages} pages, {before_time:?}; \
             compaction removed {removed} rows in {compact_time:?}; \
             whole after compaction {whole_bytes} B in {whole_pages} pages; \
             newest 20 turns {tail_bytes} B in {tail_pages} page(s), {tail_time:?}"
        );
        assert!(tail_bytes * 50 < before_bytes);
        assert_eq!(tail_pages, 1);
    }

    async fn has_summary_index(journal: &SqliteJournal) -> bool {
        sqlx::query_scalar::<_, i64>(
            "SELECT COUNT(*) FROM sqlite_master
              WHERE type = 'index' AND name = 'idx_daemon_wire_events_summaries'",
        )
        .fetch_one(&journal.pool)
        .await
        .unwrap()
            > 0
    }

    /// Opening a journal never builds the summary index: on an older
    /// daemon's large journal that parses every row. The first compaction
    /// builds it, and later opens find it (ADR-124).
    #[tokio::test]
    async fn the_summary_index_is_built_by_the_first_compaction_not_at_open() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite");
        let journal = SqliteJournal::connect(&path).await.unwrap();
        assert!(!has_summary_index(&journal).await, "open builds no index");
        journal.compact_summaries(0, 10).await.unwrap();
        assert!(has_summary_index(&journal).await, "compaction built it");
        drop(journal);
        let reopened = SqliteJournal::connect(&path).await.unwrap();
        assert!(has_summary_index(&reopened).await, "it lasts");
    }

    /// An append dropped after its commit but before the cache is updated
    /// leaves no fingerprint behind: the next append of the old metadata
    /// writes the row instead of trusting a print that no longer matches the
    /// disk (ADR-124).
    #[tokio::test]
    async fn an_append_dropped_after_its_commit_leaves_no_stale_fingerprint() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let old = meta("th_dropped");
        journal.upsert_thread(&old).await.unwrap();
        let mut new = old.clone();
        new.title = "committed, then dropped".into();

        let pause = std::sync::Arc::new(CommitPause::default());
        *journal
            .after_commit
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some(std::sync::Arc::clone(&pause));
        let writer = {
            let journal = journal.clone();
            let new = new.clone();
            tokio::spawn(async move { journal.append(&new, &[], &[]).await })
        };
        pause.committed.notified().await;
        writer.abort();
        let _ = writer.await;
        assert_eq!(journal.list_threads().await.unwrap()[0].title, new.title);

        // Back to the old metadata: the row must be rewritten.
        journal.append(&old, &[], &[]).await.unwrap();
        assert_eq!(journal.list_threads().await.unwrap()[0].title, old.title);
    }

    #[tokio::test]
    async fn boot_pruning_keeps_the_cursor_window_and_recent_boundaries() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let now = Utc::now();
        // An existing journal has no closure dates. Its bounds must not
        // be replaced by today's head when the dates are filled in.
        sqlx::query("INSERT INTO daemon_boots(boot_id, through_seq) VALUES ('legacy', 7)")
            .execute(&journal.pool)
            .await
            .unwrap();
        journal.begin_boot_at("long", now).await.unwrap();
        let closed = now + chrono::TimeDelta::days(60);
        journal.begin_boot_at("first", closed).await.unwrap();
        assert_eq!(journal.boot_end("legacy").await.unwrap(), Some(7));
        // Many restarts while a saved cursor can still be in use.
        for index in 0..RECENT_BOOTS {
            journal
                .begin_boot_at(&format!("run-{index}"), closed + CURSOR_LIFETIME)
                .await
                .unwrap();
        }
        assert_eq!(journal.boot_end("legacy").await.unwrap(), None);
        assert_eq!(journal.boot_end("long").await.unwrap(), Some(0));
        journal
            .begin_boot_at(
                "next",
                closed + CURSOR_LIFETIME + chrono::TimeDelta::seconds(1),
            )
            .await
            .unwrap();
        assert_eq!(journal.boot_end("long").await.unwrap(), None);
        assert_eq!(journal.boot_end("first").await.unwrap(), Some(0));
        journal
            .begin_boot_at("current", closed + chrono::TimeDelta::days(90))
            .await
            .unwrap();
        let closed_runs: i64 =
            sqlx::query_scalar("SELECT count(*) FROM daemon_boots WHERE through_seq IS NOT NULL")
                .fetch_one(&journal.pool)
                .await
                .unwrap();
        assert_eq!(closed_runs, RECENT_BOOTS);
        assert_eq!(journal.boot_end("next").await.unwrap(), Some(0));
        assert_eq!(journal.boot_end("current").await.unwrap(), None);
    }

    #[tokio::test]
    async fn a_restored_boot_only_vouches_for_the_events_in_the_copy() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        journal.begin_boot("before").await.unwrap();
        journal
            .append(
                &meta("thread"),
                &[],
                &vec![summary_for("thread", "original"); 100],
            )
            .await
            .unwrap();
        // This is the backup's head. The original went on to issue 120.
        journal.begin_boot("restored").await.unwrap();
        for count in [20, 5] {
            journal
                .append(
                    &meta("thread"),
                    &[],
                    &vec![summary_for("thread", "different"); count],
                )
                .await
                .unwrap();
            assert!(journal.head().await.unwrap() >= 120);
            assert_eq!(journal.boot_end("before").await.unwrap(), Some(100));
        }
        journal.begin_boot("normal").await.unwrap();
        assert_eq!(journal.boot_end("restored").await.unwrap(), Some(125));
        assert_eq!(journal.boot_end("before").await.unwrap(), Some(100));
        assert_eq!(journal.boot_end("unknown").await.unwrap(), None);
    }

    #[tokio::test]
    async fn an_older_writer_after_a_restore_cannot_extend_the_previous_boot() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        journal.begin_boot("original").await.unwrap();
        journal
            .append(
                &meta("thread"),
                &[],
                &vec![summary_for("thread", "original"); 100],
            )
            .await
            .unwrap();
        // An older daemon opens this backup first. Its INSERT doesn't
        // know about boot tracking and reuses the original's numbers.
        sqlx::query(
            "INSERT INTO daemon_wire_events(thread_id,event_json,recorded_at)
                     SELECT thread_id,event_json,recorded_at FROM daemon_wire_events LIMIT 25",
        )
        .execute(&journal.pool)
        .await
        .unwrap();
        assert_eq!(journal.head().await.unwrap(), 125);
        journal.begin_boot("upgrade").await.unwrap();
        assert_eq!(journal.boot_end("original").await.unwrap(), None);
        journal.begin_boot("next").await.unwrap();
        assert_eq!(journal.boot_end("upgrade").await.unwrap(), Some(125));
    }

    #[tokio::test]
    async fn a_copy_without_writer_tracking_cannot_certify_the_last_run() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("journal.sqlite");
        let journal = SqliteJournal::connect(&path).await.unwrap();
        journal.begin_boot("unverified").await.unwrap();
        sqlx::query("DROP TRIGGER daemon_untracked_writer")
            .execute(&journal.pool)
            .await
            .unwrap();
        drop(journal);
        let upgraded = SqliteJournal::connect(&path).await.unwrap();
        upgraded.begin_boot("tracked").await.unwrap();
        assert_eq!(upgraded.boot_end("unverified").await.unwrap(), None);
    }

    #[tokio::test]
    async fn the_journal_id_lasts_as_long_as_the_database() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("journal.sqlite");
        let journal = SqliteJournal::connect(&path).await.expect("journal");
        let id = journal.journal_id().await.unwrap().expect("an id");
        assert!(id.starts_with("jrn_"), "{id}");
        drop(journal);

        // A restart keeps it: sequences in this file keep their meaning.
        let reopened = SqliteJournal::connect(&path).await.expect("reopen");
        assert_eq!(reopened.journal_id().await.unwrap(), Some(id.clone()));

        // A new database is a new journal whose sequences start over.
        let other = SqliteJournal::connect(dir.path().join("other.sqlite"))
            .await
            .expect("other");
        let other_id = other.journal_id().await.unwrap().expect("an id");
        assert_ne!(other_id, id);
    }

    #[tokio::test]
    async fn journal_id_reads_the_id_a_daemon_reports_without_creating_anything() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("events.db");
        assert_eq!(read_journal_id(&path).await.unwrap(), None);
        assert!(!path.exists(), "asking never makes a journal");

        let journal = SqliteJournal::connect(&path).await.expect("journal");
        let id = journal.journal_id().await.unwrap().expect("an id");
        // Read while the daemon still holds it open.
        assert_eq!(read_journal_id(&path).await.unwrap(), Some(id));
    }

    #[tokio::test]
    async fn a_global_page_and_gap_cover_exactly_the_asked_range() {
        let journal = SqliteJournal::in_memory().await.expect("journal");
        let one = ThreadId::new("th_one");
        let two = ThreadId::new("th_two");
        let event = |text: &str, thread: &ThreadId| Event::Error {
            thread_id: Some(thread.clone()),
            message: text.to_owned(),
            hint: None,
            retryable: true,
        };
        for index in 0..5 {
            journal
                .append_wire(&one, &[event(&format!("一 💬 {index}"), &one)])
                .await
                .unwrap();
            journal
                .append_wire(&two, &[event(&format!("two {index}"), &two)])
                .await
                .unwrap();
        }
        let head = journal.head().await.unwrap();
        assert_eq!(head, 10);

        let page = journal.read_wire_global_page(2, 8, 3, None).await.unwrap();
        assert_eq!(
            page.iter().map(|event| event.seq).collect::<Vec<_>>(),
            [3, 4, 5]
        );
        let tail = journal
            .read_wire_global_page(5, 8, 100, None)
            .await
            .unwrap();
        assert_eq!(
            tail.iter().map(|event| event.seq).collect::<Vec<_>>(),
            [6, 7, 8]
        );

        let gap = journal.global_gap(2, 8, 100, None).await.unwrap();
        assert_eq!(gap.events, 6);
        let stored: u64 = journal
            .read_wire_since_global(2)
            .await
            .unwrap()
            .iter()
            .filter(|event| event.seq <= 8)
            .map(|event| serde_json::to_string(&event.event).unwrap().len() as u64)
            .sum();
        assert_eq!(gap.bytes, stored);
        assert_eq!(
            journal.global_gap(10, 10, 100, None).await.unwrap(),
            GlobalGap::default()
        );
        // A cap of 3 counts four rows (one past it) and no more.
        let capped = journal.global_gap(0, 10, 3, None).await.unwrap();
        assert_eq!(capped.events, 4);
        let first_four: u64 = journal
            .read_wire_since_global(0)
            .await
            .unwrap()
            .iter()
            .take(4)
            .map(|event| serde_json::to_string(&event.event).unwrap().len() as u64)
            .sum();
        assert_eq!(capped.bytes, first_four);
    }

    /// ADR-114: a connection that follows some threads replays, and counts
    /// toward the replay cap, only what its live stream would carry.
    #[tokio::test]
    async fn a_followed_gap_and_page_leave_out_other_threads_detail() {
        let journal = SqliteJournal::in_memory().await.expect("journal");
        let followed = ThreadId::new("th_followed");
        let other = ThreadId::new("th_other");
        let turn = TurnId::new("turn");
        let delta = |thread: &ThreadId| Event::MessageDelta {
            thread_id: thread.clone(),
            turn_id: turn.clone(),
            item_id: "item".into(),
            text: "字 💬".into(),
        };
        let completed = |thread: &ThreadId| Event::ItemCompleted {
            thread_id: thread.clone(),
            turn_id: turn.clone(),
            item: Item::Message {
                item_id: "item".into(),
                role: rein_protocol::MessageRole::Assistant,
                text: "token".into(),
                attachments: Vec::new(),
            },
            at: None,
        };
        let plan = |thread: &ThreadId| Event::Plan {
            thread_id: thread.clone(),
            turn_id: turn.clone(),
            entries: Vec::new(),
        };
        let started = |thread: &ThreadId| Event::TurnStarted {
            thread_id: thread.clone(),
            turn_id: turn.clone(),
            started_at: Utc::now(),
            harness: None,
        };
        // 1: other's start (always sent), 2-4: other's detail, 5: followed's
        // delta, 6: followed's item, 7: other's plan.
        journal
            .append_wire(
                &other,
                &[
                    started(&other),
                    delta(&other),
                    delta(&other),
                    completed(&other),
                ],
            )
            .await
            .unwrap();
        journal
            .append_wire(&followed, &[delta(&followed), completed(&followed)])
            .await
            .unwrap();
        journal.append_wire(&other, &[plan(&other)]).await.unwrap();
        let head = journal.head().await.unwrap();
        assert_eq!(head, 7);

        let threads = HashSet::from([followed.clone()]);
        let view = FollowedThreads {
            threads: &threads,
            max_scanned: 100,
        };
        let seqs = |page: Vec<WireEvent>| page.iter().map(|event| event.seq).collect::<Vec<_>>();
        assert_eq!(
            seqs(
                journal
                    .read_wire_global_page(0, head, 100, Some(view))
                    .await
                    .unwrap()
            ),
            [1, 5, 6]
        );
        // A page holds `limit` received rows; the next one starts after the
        // last of them and skips what is left out on the way.
        assert_eq!(
            seqs(
                journal
                    .read_wire_global_page(0, head, 2, Some(view))
                    .await
                    .unwrap()
            ),
            [1, 5]
        );
        assert_eq!(
            seqs(
                journal
                    .read_wire_global_page(5, head, 2, Some(view))
                    .await
                    .unwrap()
            ),
            [6]
        );

        let gap = journal.global_gap(0, head, 100, Some(view)).await.unwrap();
        assert_eq!(gap.events, 3);
        assert!(!gap.cut_short);
        let received: u64 = journal
            .read_wire_global_page(0, head, 100, Some(view))
            .await
            .unwrap()
            .iter()
            .map(|event| serde_json::to_string(&event.event).unwrap().len() as u64)
            .sum();
        assert_eq!(gap.bytes, received);
        // Every row costs a read: past the scan cap the stretch is cut short.
        let short = journal
            .global_gap(
                0,
                head,
                100,
                Some(FollowedThreads {
                    threads: &threads,
                    max_scanned: 6,
                }),
            )
            .await
            .unwrap();
        assert!(short.cut_short);
        let exact = journal
            .global_gap(
                0,
                head,
                100,
                Some(FollowedThreads {
                    threads: &threads,
                    max_scanned: 7,
                }),
            )
            .await
            .unwrap();
        assert!(!exact.cut_short);
    }

    /// The SQL filter names the same events [`transcript_detail_of`] does.
    #[test]
    fn transcript_detail_types_are_the_events_left_out() {
        let thread = ThreadId::new("th");
        let turn = TurnId::new("turn");
        let detail = [
            Event::MessageDelta {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                item_id: "item".into(),
                text: "token".into(),
            },
            Event::ItemCompleted {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                item: Item::Message {
                    item_id: "item".into(),
                    role: rein_protocol::MessageRole::Assistant,
                    text: "token".into(),
                    attachments: Vec::new(),
                },
                at: None,
            },
            Event::ToolCall {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                tool_call: rein_protocol::ToolCall {
                    tool_call_id: "call".into(),
                    name: "Bash".into(),
                    status: rein_protocol::ToolCallStatus::Running,
                    summary: "ls".into(),
                    input: None,
                    output: None,
                    started_at: Utc::now(),
                    completed_at: None,
                    stats: None,
                    is_command: None,
                    mcp_app: None,
                },
            },
            Event::Plan {
                thread_id: thread.clone(),
                turn_id: turn.clone(),
                entries: Vec::new(),
            },
        ];
        // Each kind the live filter leaves out is in the SQL list, and the
        // list names nothing else: a kind renamed or added on one side only
        // fails here.
        let mut left_out = Vec::new();
        for event in &detail {
            let kind = serde_json::to_value(event).unwrap()["type"]
                .as_str()
                .unwrap()
                .to_owned();
            assert!(TRANSCRIPT_DETAIL_TYPES.contains(&kind.as_str()), "{kind}");
            assert_eq!(transcript_detail_of(event), Some(&thread));
            left_out.push(kind);
        }
        left_out.sort();
        let mut listed: Vec<String> = TRANSCRIPT_DETAIL_TYPES
            .iter()
            .map(|kind| (*kind).to_owned())
            .collect();
        listed.sort();
        assert_eq!(left_out, listed);
        let started = Event::TurnStarted {
            thread_id: thread.clone(),
            turn_id: turn,
            started_at: Utc::now(),
            harness: None,
        };
        assert!(transcript_detail_of(&started).is_none());
        assert!(!TRANSCRIPT_DETAIL_TYPES.contains(&"turn_started"));
    }

    #[tokio::test]
    async fn a_parked_prompt_keeps_its_mode_ceiling_across_a_restart() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("journal.sqlite");
        let journal = SqliteJournal::connect(&path).await.expect("journal");
        let mut one = meta("th_parked");
        one.parked = Some(ParkedPrompt {
            turn_id: rein_protocol::TurnId::new("turn_one"),
            text: "carry on".into(),
            item_id: Some("item_user_one".into()),
            attachments: Vec::new(),
            mode_ceiling: Some(RuntimeMode::ApprovalRequired),
            grant: Some(rein_protocol::WorkGrant {
                client_id: "client-1".into(),
                family: "family-1".into(),
                ceiling: Some(RuntimeMode::ApprovalRequired),
            }),
        });
        journal.upsert_thread(&one).await.unwrap();
        drop(journal);

        let reopened = SqliteJournal::connect(&path).await.expect("reopen");
        let rows = reopened.list_threads().await.unwrap();
        assert_eq!(rows, vec![one]);
        assert_eq!(
            rows[0]
                .parked
                .as_ref()
                .and_then(|parked| parked.mode_ceiling),
            Some(RuntimeMode::ApprovalRequired),
            "the parked prompt lost its ceiling"
        );
    }

    #[tokio::test]
    async fn a_thread_row_written_before_agent_id_migrates_with_none() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("old.db");
        let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}?mode=rwc", path.display()))
            .await
            .expect("open old database");
        sqlx::query(
            "CREATE TABLE daemon_threads (
                thread_id      TEXT PRIMARY KEY,
                host           TEXT NOT NULL,
                harness        TEXT NOT NULL,
                title          TEXT NOT NULL,
                workspace_path TEXT NOT NULL,
                model          TEXT NOT NULL,
                created_at     TEXT NOT NULL,
                usage_json     TEXT NOT NULL,
                resume_id      TEXT,
                runtime_mode   TEXT NOT NULL DEFAULT 'approval_required',
                worktree_json  TEXT,
                parent_thread_id TEXT,
                subagent_id    TEXT
            )",
        )
        .execute(&pool)
        .await
        .expect("old schema");
        sqlx::query(
            "INSERT INTO daemon_threads
                (thread_id, host, harness, title, workspace_path, model, created_at, usage_json)
             VALUES ('th_old', 'host_local', 'claude_code', 'old', '/tmp/work', 'm', '2026-01-01T00:00:00Z', '{}')",
        )
        .execute(&pool)
        .await
        .expect("old row");
        pool.close().await;

        let journal = SqliteJournal::connect(&path).await.expect("open journal");
        let threads = journal.list_threads().await.expect("list");
        assert_eq!(threads.len(), 1);
        assert_eq!(threads[0].thread_id.as_str(), "th_old");
        assert_eq!(threads[0].agent_id, None);
        assert_eq!(threads[0].harness, HarnessKind::ClaudeCode);
    }

    /// The issue-link table as daemons wrote it before the identity columns,
    /// with one row that must survive the upgrade.
    async fn old_issue_links_schema(path: &std::path::Path) {
        let pool = sqlx::SqlitePool::connect(&format!("sqlite://{}?mode=rwc", path.display()))
            .await
            .expect("open old database");
        sqlx::query(
            "CREATE TABLE daemon_issue_links (
                thread_id  TEXT NOT NULL,
                account_id TEXT NOT NULL,
                scope_kind TEXT NOT NULL,
                scope_key  TEXT NOT NULL,
                scope_json TEXT NOT NULL,
                issue_id   TEXT NOT NULL,
                linked_at  TEXT NOT NULL,
                PRIMARY KEY (thread_id, scope_kind, scope_key, issue_id)
            )",
        )
        .execute(&pool)
        .await
        .expect("old schema");
        sqlx::query(
            "INSERT INTO daemon_issue_links
                (thread_id, account_id, scope_kind, scope_key, scope_json, issue_id, linked_at)
             VALUES ('th_1', 'lin_1', 'linear', 'team_1',
                     '{\"tracker\":\"linear\",\"team_id\":\"team_1\"}', 'issue_uuid_1',
                     '2026-01-01T00:00:00Z')",
        )
        .execute(&pool)
        .await
        .expect("old row");
        pool.close().await;
    }

    #[tokio::test]
    async fn an_issue_link_written_before_the_identity_was_stored_migrates_empty() {
        let dir = tempfile::tempdir().expect("tempdir");
        let path = dir.path().join("old-links.db");
        old_issue_links_schema(&path).await;

        let journal = SqliteJournal::connect(&path).await.expect("open journal");
        let links = journal
            .issue_links_for_thread(&ThreadId::new("th_1"))
            .await
            .expect("list");
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].issue_id, "issue_uuid_1");
        assert_eq!(links[0].identifier, None);
        assert_eq!(links[0].title, None);
    }

    /// The fallback counter is process-wide, so the tests that read it take
    /// turns even though cargo runs tests in parallel.
    fn fallback_lock() -> &'static tokio::sync::Mutex<()> {
        static LOCK: std::sync::OnceLock<tokio::sync::Mutex<()>> = std::sync::OnceLock::new();
        LOCK.get_or_init(|| tokio::sync::Mutex::new(()))
    }

    /// Arms the contention gate and disarms it on drop, so a failing
    /// assertion cannot leave every later test pausing at its migration.
    struct ArmedGate;

    impl ArmedGate {
        fn arm() -> Self {
            migration_gate::arm();
            Self
        }
    }

    impl Drop for ArmedGate {
        fn drop(&mut self) {
            migration_gate::disarm();
        }
    }

    /// Opens one journal from two daemons at the same moment, with the
    /// contention gate holding whichever one upgrades first inside its locked
    /// column check, and returns both. Panics when either open fails (a
    /// "database is locked" included) or the duplicate-column fallback ran:
    /// the lock, not the fallback, must be what makes the second opener see
    /// the first one's columns. The caller holds `fallback_lock` and the gate.
    async fn open_concurrently(path: &std::path::Path, attempt: usize) -> Vec<SqliteJournal> {
        migration_gate::reset_fallbacks();
        let barrier = std::sync::Arc::new(tokio::sync::Barrier::new(2));
        let mut handles = Vec::new();
        for _ in 0..2 {
            let path = path.to_path_buf();
            let barrier = barrier.clone();
            handles.push(tokio::spawn(async move {
                barrier.wait().await;
                SqliteJournal::connect(&path).await
            }));
        }
        let mut opened = Vec::new();
        for handle in handles {
            let journal = handle
                .await
                .expect("the daemon task ran")
                .unwrap_or_else(|error| {
                    panic!("both daemons must open the same journal (attempt {attempt}): {error}")
                });
            opened.push(journal);
        }
        assert_eq!(
            migration_gate::fallbacks(),
            0,
            "a locked upgrade never reached the duplicate-column fallback (attempt {attempt})"
        );
        opened
    }

    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_daemons_open_one_old_journal_without_a_race() {
        let _counting = fallback_lock().lock().await;
        // Hold every daemon at its column check long enough for the other one
        // to reach the same point, so the two upgrades really contend.
        let _gate = ArmedGate::arm();
        for attempt in 0..3 {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("old-links-race.db");
            // The core schema is applied once, so the only upgrade left is
            // the daemon's own, which both processes run at startup.
            drop(SqliteEventStore::connect(&path).await.expect("core schema"));
            old_issue_links_schema(&path).await;

            let opened = open_concurrently(&path, attempt).await;
            let links = opened[0]
                .issue_links_for_thread(&ThreadId::new("th_1"))
                .await
                .expect("list");
            assert_eq!(links.len(), 1, "the row survives the upgrade");
            assert_eq!(links[0].issue_id, "issue_uuid_1");
            assert_eq!(links[0].identifier, None);
        }
    }

    /// A journal from before the cached PR outcome is missing four
    /// `daemon_pr_links` columns at once. Two daemons starting together add
    /// them in one locked upgrade: neither waits past its busy timeout, and
    /// neither reaches the duplicate-column fallback.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn two_daemons_add_the_pr_outcome_columns_to_one_old_journal() {
        let _counting = fallback_lock().lock().await;
        let _gate = ArmedGate::arm();
        for attempt in 0..3 {
            let dir = tempfile::tempdir().expect("tempdir");
            let path = dir.path().join("old-pr-links-race.db");
            drop(SqliteEventStore::connect(&path).await.expect("core schema"));
            old_pr_links_schema(&path).await;

            let opened = open_concurrently(&path, attempt).await;
            let thread_id = ThreadId::new("th_old");
            for journal in &opened {
                let links = journal.pr_links_for_thread(&thread_id).await.expect("list");
                assert_eq!(links.len(), 1, "the link survives the upgrade");
                assert_eq!(links[0].outcome, None, "an old link has no cached outcome");
            }
            // Both daemons can write the new columns.
            let checked = DateTime::parse_from_rfc3339("2026-11-21T10:05:00Z")
                .unwrap()
                .with_timezone(&Utc);
            let closed = PrLinkOutcome {
                state: PrLinkEnd::Closed,
                merged_at: None,
                closed_at: Some(checked),
                checked_at: checked,
            };
            opened[1]
                .set_pr_link_outcome(&thread_id, &outcome_repo(), 7, Some(&closed))
                .await
                .expect("record the outcome");
            let links = opened[0]
                .pr_links_for_thread(&thread_id)
                .await
                .expect("list");
            assert_eq!(links[0].outcome, Some(closed));
        }
    }

    #[tokio::test]
    async fn a_column_another_writer_already_added_counts_as_applied() {
        let _counting = fallback_lock().lock().await;
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut conn = journal.pool.acquire().await.expect("connection");
        sqlx::query("CREATE TABLE probe (id TEXT)")
            .execute(&mut *conn)
            .await
            .expect("probe table");
        migration_gate::reset_fallbacks();
        add_columns(&mut conn, "probe", &[("note", "TEXT")])
            .await
            .expect("add the column");
        // A writer that did not check first (an older build) reaches its own
        // `ALTER` after ours: the column is already there.
        alter_add_column(&mut conn, "probe", "note", "TEXT")
            .await
            .expect("a duplicate column is already applied");
        assert_eq!(migration_gate::fallbacks(), 1, "the fallback ran once");
    }

    /// The first attempt's time is kept, so a migration that runs again
    /// judges the journal as of that attempt, and starting is not finishing.
    #[tokio::test]
    async fn a_migration_keeps_its_first_start_time() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let first = DateTime::from_timestamp(1_700_000_000, 0).unwrap();
        let later = first + chrono::TimeDelta::days(5);
        assert_eq!(
            journal.migration_started("example", first).await.unwrap(),
            first
        );
        assert_eq!(
            journal.migration_started("example", later).await.unwrap(),
            first,
            "a re-run reads the first attempt's time"
        );
        assert!(!journal.migration_applied("example").await.unwrap());
        journal.mark_migration_applied("example").await.unwrap();
        assert!(journal.migration_applied("example").await.unwrap());
        assert_eq!(
            journal.migration_started("example", later).await.unwrap(),
            first
        );
    }

    #[tokio::test]
    async fn wire_sequences_are_global_and_monotonic() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_one");
        let two = meta("th_two");

        let first = journal
            .append(
                &one,
                &[ThreadEvent::TurnQueued { at: Utc::now() }],
                &[Event::ThreadUpserted(summary())],
            )
            .await
            .unwrap();
        let second = journal
            .append_wire(
                &two.thread_id,
                &[summary_for(two.thread_id.as_str(), "second")],
            )
            .await
            .unwrap();
        assert_eq!(first, vec![1]);
        assert_eq!(second, vec![2], "sequences are daemon-global");
    }

    #[tokio::test]
    async fn metadata_round_trips() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_one");
        journal.upsert_thread(&one).await.unwrap();
        let rows = journal.list_threads().await.unwrap();
        assert_eq!(rows, vec![one]);
    }

    /// What brings a removed worktree back survives a restart (ADR-264).
    #[tokio::test]
    async fn a_thread_s_checkout_round_trips() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut one = meta("th_worktree");
        one.checkout = Some(ThreadCheckout {
            path: one.workspace_path.clone(),
            common_dir: "/code/api/.git".into(),
            branch: Some("feat/x".into()),
            head: Some("abc".into()),
            owner: Some("019b5c1e7f007a1b8c2d3e4f5a6b7c8d".into()),
            restoring: Some("019b5c1e7f017a1b8c2d3e4f5a6b7c8d".into()),
            foreign: Some(true),
            minted: Some(crate::worktrees::ownership::Minted { from: 1, by: 2 }),
        });
        one.on_pull_request = true;
        journal.upsert_thread(&one).await.unwrap();
        assert_eq!(journal.list_threads().await.unwrap(), vec![one]);
    }

    /// Only a record that says so lets a pull request's thread run what its
    /// code brings: one that is missing, unreadable, or from before the field
    /// does not (ADR-266). Any other thread needs no record.
    #[tokio::test]
    async fn a_pull_request_thread_without_a_readable_record_holds_foreign_code() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut pull = meta("th_pull");
        pull.on_pull_request = true;
        journal.upsert_thread(&pull).await.unwrap();
        journal.upsert_thread(&meta("th_own")).await.unwrap();
        let here = pull.workspace_path.as_str();
        let record = |path: &str, more: &str| {
            Some(format!(r#"{{"path":"{path}","common_dir":"/g"{more}}}"#))
        };
        for (json, foreign) in [
            (None, true),
            (Some("{".to_owned()), true),
            (
                Some(r#"{"common_dir":"/g","branch":"rein/pr-7"}"#.to_owned()),
                true,
            ),
            (record(here, r#","foreign":"maybe""#), true),
            (record(here, r#","branch":"rein/pr-7""#), true),
            (record(here, r#","foreign":true"#), true),
            (record(here, r#","foreign":false"#), false),
            // An older daemon moved it to its project, away from that code.
            (record("/left", r#","foreign":null"#), false),
        ] {
            sqlx::query("UPDATE daemon_threads SET checkout_json = ?")
                .bind(json.as_deref())
                .execute(&journal.pool)
                .await
                .unwrap();
            for meta in journal.list_threads().await.unwrap() {
                let expected = match meta.on_pull_request {
                    true => foreign,
                    // A fork's checkout is one whoever works in it.
                    false => json
                        .as_ref()
                        .is_some_and(|json| json.contains(r#""foreign":true"#)),
                };
                assert_eq!(meta.has_foreign_code(), expected, "{json:?}");
            }
        }
    }

    /// An older daemon that moves the thread to its project does not know the
    /// record. It is about the folder the thread left, so it is not read back.
    #[tokio::test]
    async fn a_checkout_of_a_folder_the_thread_left_is_forgotten() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut one = meta("th_worktree");
        one.worktree = Some(WorktreeRequest::Named("feat/x".into()));
        one.checkout = Some(ThreadCheckout {
            path: one.workspace_path.clone(),
            common_dir: "/code/api/.git".into(),
            branch: Some("feat/x".into()),
            foreign: None,
            ..ThreadCheckout::default()
        });
        journal.upsert_thread(&one).await.unwrap();
        sqlx::query(
            "UPDATE daemon_threads SET workspace_path = '/code/api',
                worktree_identity_json = 'null' WHERE thread_id = 'th_worktree'",
        )
        .execute(&journal.pool)
        .await
        .unwrap();
        let moved = journal.list_threads().await.unwrap().remove(0);
        assert_eq!(moved.workspace_path, "/code/api");
        assert_eq!(moved.checkout, None);
        assert_eq!(
            crate::worktrees::create::restore::Target::of(&moved),
            None,
            "its messages go to the project"
        );
    }

    /// An effort and a tier belong to the model they were chosen for. An older
    /// daemon that gives the task another one leaves them behind.
    #[tokio::test]
    async fn a_schedule_s_effort_goes_with_its_model() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let at = Utc::now();
        let task = ScheduleTask {
            task_id: ScheduleTaskId::new("task_one"),
            name: "Nightly".into(),
            host: HostId::new("host_test"),
            workspace_path: "/code/api".into(),
            harness: HarnessKind::ClaudeCode,
            agent_id: None,
            model: "claude-opus".into(),
            reasoning_effort: Some("max".into()),
            fast: Some(true),
            runtime_mode: RuntimeMode::ApprovalRequired,
            prompt: "Review".into(),
            schedule: ScheduleSpec::Every {
                count: 1,
                unit: rein_protocol::IntervalUnit::Hours,
            },
            webhook_filters: Some(Vec::new()),
            webhook_filtered: None,
            timezone: "UTC".into(),
            destination: ScheduleDestination::NewThread,
            enabled: true,
            thread_id: None,
            webhook_path: None,
            webhook_path_set: false,
            once_consumed: false,
            once_consumed_slot: None,
            once_retry: None,
            once_retry_at: None,
            next_run_at: None,
            last_run: None,
            created_at: at,
            updated_at: at,
        };
        journal.upsert_schedule(&task).await.unwrap();
        let read = journal.schedule(&task.task_id).await.unwrap().unwrap();
        assert_eq!(read, task);
        for change in ["harness = 'codex'", "model = 'claude-haiku'"] {
            journal.upsert_schedule(&task).await.unwrap();
            sqlx::query(&format!("UPDATE daemon_schedules SET {change}"))
                .execute(&journal.pool)
                .await
                .unwrap();
            for read in [
                journal.schedule(&task.task_id).await.unwrap().unwrap(),
                journal.list_schedules().await.unwrap().remove(0),
            ] {
                assert_eq!((read.reasoning_effort, read.fast), (None, None), "{change}");
            }
        }
    }

    /// A fork's lineage is part of its row, so a restart shows where it came
    /// from without any other table.
    #[tokio::test]
    async fn a_forked_row_round_trips_its_lineage() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut one = meta("th_fork");
        one.forked_from = Some(ForkOrigin {
            thread_id: ThreadId::new("th_source"),
            turn_id: rein_protocol::TurnId::new("turn_source"),
            project_path: Some("/code/api".into()),
            native_fork: true,
            provider_turn_id: None,
        });
        journal.upsert_thread(&one).await.unwrap();
        assert_eq!(journal.list_threads().await.unwrap(), vec![one]);
    }

    /// The journal reader forks use keeps each message's own time, falls back
    /// to the journal time for a live item, and knows which turns completed.
    #[tokio::test]
    async fn journaled_turns_keep_message_times_and_completion() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_turns");
        let thread_id = one.thread_id.clone();
        let first = rein_protocol::TurnId::new("turn_1");
        let second = rein_protocol::TurnId::new("turn_2");
        let imported_at = DateTime::parse_from_rfc3339("2026-02-03T04:05:06Z")
            .unwrap()
            .with_timezone(&Utc);
        journal
            .append(
                &one,
                &[],
                &[
                    Event::TurnStarted {
                        harness: None,
                        thread_id: thread_id.clone(),
                        turn_id: first.clone(),
                        started_at: Utc::now(),
                    },
                    Event::ItemCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: first.clone(),
                        item: Item::Message {
                            item_id: "i1".into(),
                            role: rein_protocol::MessageRole::User,
                            text: "a live prompt".into(),
                            attachments: Vec::new(),
                        },
                        at: None,
                    },
                    Event::TurnCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: first.clone(),
                        usage: Usage::default(),
                        status: rein_protocol::TurnStatus::Completed,
                        changes: None,
                        goal_continues: false,
                    },
                    Event::ItemCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: second.clone(),
                        item: Item::Message {
                            item_id: "i2".into(),
                            role: rein_protocol::MessageRole::Assistant,
                            text: "an imported reply".into(),
                            attachments: Vec::new(),
                        },
                        at: Some(imported_at),
                    },
                ],
            )
            .await
            .unwrap();

        let turns = journal.read_journaled_turns(&thread_id).await.unwrap();
        assert_eq!(turns.len(), 2);
        assert_eq!(turns[0].turn_id, first);
        assert!(turns[0].completed());
        assert_eq!(turns[0].messages().len(), 1);
        assert_eq!(turns[0].messages()[0].1, "a live prompt");
        assert!(
            turns[0].messages()[0].2 > imported_at,
            "a live item falls back to when the journal wrote it"
        );
        assert_eq!(turns[1].turn_id, second);
        assert!(!turns[1].completed());
        assert_eq!(turns[1].messages()[0].2, imported_at);
    }

    /// The reader keeps what the transcript showed, not only its messages: a
    /// tool call, the plan, an error row, a limit row, an attachment, and a
    /// reply that only ever streamed.
    #[tokio::test]
    async fn a_journaled_turn_keeps_every_visible_record() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = ThreadId::new("th_items");
        let one = meta("th_items");
        let attachment = rein_protocol::Attachment {
            id: rein_protocol::AttachmentId::new("att_one"),
            name: "shot.png".into(),
            mime: "image/png".into(),
            size: 4,
            local_path: "/tmp/shot.png".into(),
        };
        let turn_id = rein_protocol::TurnId::new("turn_one");
        let started_at = Utc::now() - chrono::Duration::minutes(2);
        let tool_call = rein_protocol::ToolCall {
            tool_call_id: "call_one".into(),
            name: "Bash".into(),
            status: rein_protocol::ToolCallStatus::Completed,
            summary: "ls".into(),
            input: None,
            output: None,
            started_at,
            completed_at: Some(started_at),
            stats: None,
            is_command: None,
            mcp_app: None,
        };
        let plan = vec![rein_protocol::PlanStep {
            content: "look".into(),
            status: "completed".into(),
            priority: "high".into(),
        }];
        journal
            .append(
                &one,
                &[],
                &[
                    Event::TurnStarted {
                        harness: None,
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        started_at,
                    },
                    Event::ItemCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        item: Item::Message {
                            item_id: "item_user".into(),
                            role: rein_protocol::MessageRole::User,
                            text: "look at this".into(),
                            attachments: vec![attachment.clone()],
                        },
                        at: Some(started_at),
                    },
                    Event::MessageDelta {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        item_id: "item_reply".into(),
                        text: "half a ".into(),
                    },
                    Event::ToolCall {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        tool_call: tool_call.clone(),
                    },
                    Event::Plan {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        entries: plan.clone(),
                    },
                    Event::Error {
                        thread_id: Some(thread_id.clone()),
                        message: "a tool failed".into(),
                        hint: None,
                        retryable: true,
                    },
                    Event::UsageLimitHit {
                        thread_id: thread_id.clone(),
                        reset_at: None,
                        auto_resume: false,
                    },
                    Event::MessageDelta {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        item_id: "item_reply".into(),
                        text: "reply".into(),
                    },
                    Event::TurnCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        usage: Usage::default(),
                        status: rein_protocol::TurnStatus::Completed,
                        changes: None,
                        goal_continues: false,
                    },
                ],
            )
            .await
            .unwrap();
        journal
            .note_native_turn(&thread_id, &turn_id, "provider-turn-1")
            .await
            .unwrap();

        let turns = journal.read_journaled_turns(&thread_id).await.unwrap();
        assert_eq!(turns.len(), 1);
        let turn = &turns[0];
        assert!(turn.completed());
        assert_eq!(turn.started_at, Some(started_at));
        assert_eq!(turn.native_turn_id.as_deref(), Some("provider-turn-1"));
        assert_eq!(turn.items.len(), 6, "{:?}", turn.items);
        match &turn.items[0] {
            JournaledItem::Item { item, at } => {
                assert_eq!(*at, started_at);
                assert_eq!(
                    item,
                    &Item::Message {
                        item_id: "item_user".into(),
                        role: rein_protocol::MessageRole::User,
                        text: "look at this".into(),
                        attachments: vec![attachment],
                    }
                );
            }
            other => panic!("expected the user message, got {other:?}"),
        }
        match &turn.items[1] {
            JournaledItem::Item { item, .. } => assert_eq!(
                item,
                &Item::Message {
                    item_id: "item_reply".into(),
                    role: rein_protocol::MessageRole::Assistant,
                    // A reply that only streamed is rebuilt from its deltas.
                    text: "half a reply".into(),
                    attachments: Vec::new(),
                }
            ),
            other => panic!("expected the streamed reply, got {other:?}"),
        }
        assert_eq!(turn.items[2], JournaledItem::ToolCall { tool_call });
        assert_eq!(turn.items[3], JournaledItem::Plan { entries: plan });
        assert!(matches!(
            &turn.items[4],
            JournaledItem::Error {
                message,
                retryable: true,
                ..
            } if message == "a tool failed"
        ));
        assert!(matches!(
            &turn.items[5],
            JournaledItem::Limit {
                reset_at: None,
                auto_resume: false,
                ..
            }
        ));
    }

    /// The fallback from a dead native resume changes only its own fields, and
    /// only on the switch it saw.
    ///
    /// It spends both native origins: an import's saved conversation and a
    /// fork's copy, each of which must never be tried again after the fallback.
    #[tokio::test]
    async fn a_fallback_write_is_generation_checked_and_field_limited() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut one = meta("th_one");
        one.resume_id = Some("saved-session".into());
        one.agent_fingerprint = Some("old command".into());
        one.title = "keep me".into();
        one.model = "keep-the-model".into();
        one.imported = Some(ImportedOrigin {
            source: rein_protocol::ImportSource::ClaudeCode,
            source_path: "/tmp/work/saved.jsonl".into(),
            session_id: Some("saved-session".into()),
            project_path: None,
            native_resume: true,
        });
        one.forked_from = Some(ForkOrigin {
            thread_id: ThreadId::new("th_source"),
            turn_id: rein_protocol::TurnId::new("turn_source"),
            project_path: None,
            native_fork: true,
            provider_turn_id: None,
        });
        one.switch_generation = 4;
        journal.upsert_thread(&one).await.unwrap();

        assert!(
            !journal
                .fall_back_from_native_resume(&one.thread_id, 3, false)
                .await
                .unwrap(),
            "an older switch's write was accepted"
        );
        let row = journal.list_threads().await.unwrap().remove(0);
        assert_eq!(row.resume_id.as_deref(), Some("saved-session"));
        assert_eq!(row.agent_fingerprint.as_deref(), Some("old command"));
        assert!(
            row.forked_from
                .as_ref()
                .is_some_and(|forked| forked.native_fork),
            "a refused fallback spent the fork's native attempt"
        );

        assert!(
            journal
                .fall_back_from_native_resume(&one.thread_id, 4, false)
                .await
                .unwrap(),
            "the fallback on the current switch was refused"
        );
        let row = journal.list_threads().await.unwrap().remove(0);
        assert!(row.resume_id.is_none(), "the dead resume id survived");
        assert!(row.agent_fingerprint.is_none(), "the dead command survived");
        assert!(row.handoff_pending, "the history is not owed");
        assert!(
            row.imported
                .as_ref()
                .is_some_and(|imported| !imported.native_resume),
            "the import's native resume was not spent"
        );
        assert!(
            row.forked_from
                .as_ref()
                .is_some_and(|forked| !forked.native_fork),
            "the fork's native attempt was not spent"
        );
        // Everything the fallback does not own is left exactly as it was.
        assert_eq!(row.title, "keep me");
        assert_eq!(row.model, "keep-the-model");
        assert_eq!(row.switch_generation, 4);
        assert!(
            row.pending_rewind.is_none(),
            "a plain fallback invented a rewind"
        );
    }

    /// A fallback that replaces a refused native boundary records the handoff,
    /// in the same generation-checked statement.
    #[tokio::test]
    async fn a_rewind_fallback_records_the_handoff_it_replaces_it_with() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut one = meta("th_one");
        one.resume_id = Some("saved-session".into());
        one.pending_rewind = Some(rein_protocol::PendingRewind::Native {
            session: rein_protocol::SessionRewind::ResumeAtMessage {
                message: "msg_1".into(),
            },
        });
        one.switch_generation = 2;
        journal.upsert_thread(&one).await.unwrap();

        assert!(
            journal
                .fall_back_from_native_resume(&one.thread_id, 2, true)
                .await
                .unwrap(),
            "the fallback on the current switch was refused"
        );
        let row = journal.list_threads().await.unwrap().remove(0);
        assert_eq!(
            row.pending_rewind,
            Some(rein_protocol::PendingRewind::Handoff),
            "the refused native boundary was not replaced by the handoff"
        );
        assert!(row.handoff_pending);
    }

    #[tokio::test]
    async fn replay_keeps_choices_but_omits_old_typed_answers_across_pages() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let id = ThreadId::new("old");
        let request = |choice: &str, kind| Event::ApprovalRequested {
            thread_id: id.clone(),
            turn_id: TurnId::new("turn"),
            approval_id: "same".into(),
            subagent_id: None,
            native_subagent: None,
            kind,
            prompt: "Which?".into(),
            questions: vec![],
            options: vec![rein_protocol::ApprovalOption {
                id: choice.into(),
                label: "First".into(),
                decision: None,
            }],
        };
        let ask = |choice: &str| request(choice, rein_protocol::ApprovalKind::Question);
        let answer = |public_answer| Event::ApprovalResolved {
            thread_id: id.clone(),
            approval_id: "same".into(),
            option_id: Some("first".into()),
            public_answer,
            by_device: None,
        };
        let rows = journal
            .append_wire(
                &id,
                &[
                    ask("first"),
                    answer(None),
                    ask("second"),
                    answer(None),
                    ask("second"),
                    answer(Some(true)),
                ],
            )
            .await
            .unwrap();
        let page = journal
            .read_wire_global_page(rows[2], rows[5], 1, None)
            .await
            .unwrap();
        assert!(matches!(
            &page[0].event,
            Event::ApprovalResolved {
                option_id: None,
                public_answer: Some(false),
                ..
            }
        ));
        let all = journal.read_wire_since(&id, 0).await.unwrap();
        assert_eq!(all[1].event, answer(None));
        assert_eq!(all[3], page[0]);
        assert_eq!(all[5].event, answer(Some(true)));
        let stored: String =
            sqlx::query_scalar("SELECT event_json FROM daemon_wire_events WHERE seq = ?")
                .bind(rows[3] as i64)
                .fetch_one(&journal.reader)
                .await
                .unwrap();
        assert_eq!(owned_event(&stored, &id).unwrap(), answer(None));
        // An old permission says what was decided, whichever ids its card had.
        let allowed = [
            request("other", rein_protocol::ApprovalKind::Permission),
            answer(None),
        ];
        let last = journal.append_wire(&id, &allowed).await.unwrap()[0];
        let page = journal.read_wire_since(&id, last).await.unwrap();
        assert_eq!(page[0].event, answer(None));
        // A card that is no text any more keeps nothing else from being read.
        let rows = journal
            .append_wire(&id, &[ask("other"), answer(None)])
            .await
            .unwrap();
        sqlx::query(
            "UPDATE daemon_wire_events
             SET event_json = replace(event_json, 'Which?', CAST(x'FF' AS TEXT)) WHERE seq = ?",
        )
        .bind(rows[0] as i64)
        .execute(&journal.pool)
        .await
        .unwrap();
        let page = journal.read_wire_since(&id, rows[0]).await.unwrap();
        assert!(matches!(
            page[0].event,
            Event::ApprovalResolved {
                option_id: None,
                public_answer: Some(false),
                ..
            }
        ));
    }

    #[tokio::test]
    async fn replay_filters_by_thread_and_sequence() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_one");
        let two = meta("th_two");

        journal
            .append(
                &one,
                &[ThreadEvent::TurnQueued { at: Utc::now() }],
                &[
                    Event::ThreadUpserted(summary()),
                    Event::AgentStateChanged {
                        thread_id: ThreadId::new("th_one"),
                        state: AgentState::Thinking,
                    },
                ],
            )
            .await
            .unwrap();
        journal
            .append_wire(
                &two.thread_id,
                &[summary_for(two.thread_id.as_str(), "second")],
            )
            .await
            .unwrap();

        let all = journal.read_wire_since(&one.thread_id, 0).await.unwrap();
        assert_eq!(all.len(), 2);
        assert_eq!(all[0].seq, 1);
        assert_eq!(all[1].seq, 2);

        let tail = journal.read_wire_since(&one.thread_id, 1).await.unwrap();
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].seq, 2);
        assert!(
            journal
                .read_wire_since(&one.thread_id, 2)
                .await
                .unwrap()
                .is_empty()
        );
    }

    #[tokio::test]
    async fn head_reports_the_last_allocated_sequence() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        assert_eq!(journal.head().await.unwrap(), 0);

        let one = meta("th_one");
        journal
            .append(
                &one,
                &[ThreadEvent::TurnQueued { at: Utc::now() }],
                &[Event::ThreadUpserted(summary())],
            )
            .await
            .unwrap();
        journal
            .append_wire(&one.thread_id, &[Event::ThreadUpserted(summary())])
            .await
            .unwrap();

        assert_eq!(journal.head().await.unwrap(), 2);
    }

    #[tokio::test]
    async fn search_and_replay_skip_foreign_events_before_their_limits() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let owner = ThreadId::new("owner");
        let other = ThreadId::new("other");
        journal
            .append_wire(&owner, &long_turn(&owner, 1, 0, "first")[..1])
            .await
            .unwrap();
        journal
            .append_wire(&owner, &long_turn(&other, 2, 0, "foreign")[..1])
            .await
            .unwrap();
        sqlx::query("INSERT INTO daemon_wire_events(thread_id,event_json,recorded_at) VALUES ('owner','{}','now')")
            .execute(&journal.pool).await.unwrap();
        journal
            .append_wire(&owner, &[delta("owner", "later")])
            .await
            .unwrap();
        let scope = HashSet::from([owner.clone()]);
        let messages = journal
            .messages_before(None, 1, Some(&scope))
            .await
            .unwrap();
        assert_eq!(messages.len(), 1);
        assert_eq!(messages[0].text, "question 1");
        assert!(journal.read_wire_since(&owner, 0).await.is_err());
        assert!(
            journal
                .read_wire_of_types(&owner, &["item_completed"])
                .await
                .is_err()
        );
        let events = journal.read_wire_since_global(0).await.unwrap();
        assert_eq!(events.iter().map(|e| e.seq).collect::<Vec<_>>(), [1, 4]);
        let page = journal.read_wire_global_page(1, 4, 1, None).await.unwrap();
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].seq, 4);
    }

    #[tokio::test]
    async fn global_replay_spans_threads_in_sequence_order() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_one");
        let two = meta("th_two");
        journal
            .append(
                &one,
                &[ThreadEvent::TurnQueued { at: Utc::now() }],
                &[Event::ThreadUpserted(summary())],
            )
            .await
            .unwrap();
        journal
            .append_wire(
                &two.thread_id,
                &[summary_for(two.thread_id.as_str(), "second")],
            )
            .await
            .unwrap();

        let replayed = journal.read_wire_since_global(1).await.unwrap();
        assert_eq!(replayed.len(), 1);
        assert_eq!(replayed[0].seq, 2);
        assert_eq!(replayed[0].thread_id, two.thread_id);
    }

    #[tokio::test]
    async fn domain_log_is_readable_for_restart_replay() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_one");
        journal
            .append(
                &one,
                &[
                    ThreadEvent::TurnStarted { at: Utc::now() },
                    ThreadEvent::TurnCompleted {
                        status: rein_protocol::TurnStatus::Completed,
                        at: Utc::now(),
                    },
                ],
                &[],
            )
            .await
            .unwrap();
        let domain = journal.read_domain(&one.thread_id).await.unwrap();
        assert_eq!(domain.len(), 2);
    }

    #[tokio::test]
    async fn append_is_atomic_when_the_wire_insert_fails() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_one");
        sqlx::query("DROP TABLE daemon_wire_events")
            .execute(&journal.pool)
            .await
            .unwrap();

        let result = journal
            .append(
                &one,
                &[ThreadEvent::TurnStarted { at: Utc::now() }],
                &[Event::ThreadUpserted(summary())],
            )
            .await;
        assert!(result.is_err(), "the wire insert must fail");

        assert!(
            journal
                .read_domain(&one.thread_id)
                .await
                .unwrap()
                .is_empty(),
            "a failed append must not leave a domain event behind"
        );
        assert!(
            journal.list_threads().await.unwrap().is_empty(),
            "a failed append must not leave the thread row behind"
        );
    }

    #[tokio::test]
    async fn a_guest_answer_is_looked_up_by_its_request_id() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_one");
        let wire = vec![
            Event::GuestRequestResolved {
                thread_id: one.thread_id.clone(),
                request_id: "greq_one".into(),
                sent: true,
            },
            Event::GuestRequestResolved {
                thread_id: one.thread_id.clone(),
                request_id: "greq_two".into(),
                sent: false,
            },
        ];
        journal.append(&one, &[], &wire).await.unwrap();

        assert!(
            journal
                .guest_resolution_exists(&one.thread_id, "greq_one")
                .await
                .unwrap()
        );
        assert!(
            journal
                .guest_resolution_exists(&one.thread_id, "greq_two")
                .await
                .unwrap()
        );
        assert!(
            !journal
                .guest_resolution_exists(&one.thread_id, "greq_three")
                .await
                .unwrap(),
            "another request's answer was taken for this one"
        );
        let other = meta("th_two");
        assert!(
            !journal
                .guest_resolution_exists(&other.thread_id, "greq_one")
                .await
                .unwrap(),
            "another thread's answer was taken for this one"
        );
    }

    #[tokio::test]
    async fn one_row_lookups_never_read_the_whole_thread() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_one");
        let turn = TurnId::new("tu_one");
        let message = |id: &str, at: Option<DateTime<Utc>>| Event::ItemCompleted {
            thread_id: one.thread_id.clone(),
            turn_id: turn.clone(),
            item: Item::Message {
                item_id: id.to_owned(),
                role: rein_protocol::MessageRole::Assistant,
                text: "text".into(),
                attachments: Vec::new(),
            },
            at,
        };
        let older = DateTime::parse_from_rfc3339("2026-08-24T09:00:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let newest = DateTime::parse_from_rfc3339("2026-08-24T11:59:00.123456789Z")
            .unwrap()
            .with_timezone(&Utc);
        assert_eq!(
            journal
                .latest_item_completed_at(&one.thread_id)
                .await
                .unwrap(),
            None
        );
        let wire = vec![
            message("it_1", Some(older)),
            message("it_2", Some(newest)),
            // Written by rein itself: no source time, so it does not count.
            message("it_3", None),
            Event::GuestRequested {
                thread_id: one.thread_id.clone(),
                request: rein_protocol::GuestRequest {
                    request_id: "greq_one".into(),
                    thread_id: one.thread_id.clone(),
                    text: "hello".into(),
                    attachments: Vec::new(),
                    created_at: Utc::now(),
                },
            },
            Event::ThreadUpserted(summary()),
        ];
        journal.append(&one, &[], &wire).await.unwrap();
        let reads = journal.whole_thread_reads();

        assert_eq!(
            journal
                .latest_item_completed_at(&one.thread_id)
                .await
                .unwrap(),
            Some(newest)
        );
        assert!(
            journal
                .guest_card_exists(&one.thread_id, "greq_one")
                .await
                .unwrap()
        );
        assert!(
            !journal
                .guest_card_exists(&one.thread_id, "greq_two")
                .await
                .unwrap()
        );
        assert!(
            !journal
                .guest_card_exists(&meta("th_two").thread_id, "greq_one")
                .await
                .unwrap(),
            "another thread's card was taken for this one"
        );
        assert_eq!(journal.whole_thread_reads(), reads);
    }

    #[tokio::test]
    async fn a_claimed_source_commits_its_thread_once() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let imported_meta = meta("th_imported");
        let claim = ImportedSourceRecord {
            key: "claude_code:session-1".into(),
            thread_id: imported_meta.thread_id.clone(),
            path: "/tmp/session-1.jsonl".into(),
            imported_at: Utc::now(),
        };
        let wire = vec![summary_for(imported_meta.thread_id.as_str(), "imported")];

        let first = journal
            .commit_thread_import(&claim, &imported_meta, &[], &wire)
            .await
            .unwrap();
        assert!(first.is_some(), "the first claim writes the thread");
        assert_eq!(journal.list_threads().await.unwrap().len(), 1);

        // A second run with the same source writes nothing, as an overlapping
        // run or a retry after a completed import would.
        let second_meta = meta("th_other");
        let mut second_claim = claim.clone();
        second_claim.thread_id = second_meta.thread_id.clone();
        let second = journal
            .commit_thread_import(&second_claim, &second_meta, &[], &wire)
            .await
            .unwrap();
        assert!(second.is_none(), "an existing claim is not imported again");
        let metas = journal.list_threads().await.unwrap();
        assert_eq!(metas.len(), 1);
        assert_eq!(metas[0].thread_id.as_str(), "th_imported");
    }

    #[tokio::test]
    async fn claiming_a_session_rechecks_active_and_retired_owners_inside_the_write() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut incoming = meta("th_incoming");
        incoming.resume_id = Some("late".into());
        let claim = ImportedSourceRecord {
            key: "claude_code:session:late".into(),
            thread_id: incoming.thread_id.clone(),
            path: "/tmp/late.jsonl".into(),
            imported_at: Utc::now(),
        };
        assert!(journal.owned_sessions().await.unwrap().is_empty());
        let mut owner = meta("th_owner");
        for resume in [Some("late".to_owned()), None] {
            owner.resume_id = resume;
            journal.upsert_thread(&owner).await.unwrap();
            assert!(
                journal
                    .commit_thread_import(&claim, &incoming, &[], &[])
                    .await
                    .unwrap()
                    .is_none()
            );
            assert!(journal.list_imported_sources().await.unwrap().is_empty());
            assert_eq!(journal.list_threads().await.unwrap().len(), 1);
        }
        incoming.harness = HarnessKind::Codex;
        let other = ImportedSourceRecord {
            key: "codex:session:late".into(),
            ..claim
        };
        assert!(
            journal
                .commit_thread_import(&other, &incoming, &[], &[])
                .await
                .unwrap()
                .is_some()
        );
    }

    #[tokio::test]
    async fn a_failed_import_write_leaves_no_claim_behind() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let imported_meta = meta("th_imported");
        let claim = ImportedSourceRecord {
            key: "claude_code:session-2".into(),
            thread_id: imported_meta.thread_id.clone(),
            path: "/tmp/session-2.jsonl".into(),
            imported_at: Utc::now(),
        };
        // A wire event that cannot be written rolls the claim back with it.
        let wire = vec![summary_for(imported_meta.thread_id.as_str(), "imported")];
        sqlx::query("CREATE TRIGGER fail_wire BEFORE INSERT ON daemon_wire_events BEGIN SELECT RAISE(ABORT, 'injected failure'); END")
            .execute(&journal.pool)
            .await
            .unwrap();
        assert!(
            journal
                .commit_thread_import(&claim, &imported_meta, &[], &wire)
                .await
                .is_err()
        );
        assert!(journal.list_imported_sources().await.unwrap().is_empty());
        assert!(journal.list_threads().await.unwrap().is_empty());
    }

    fn page_event(thread_id: &ThreadId, index: usize, text_bytes: usize) -> Event {
        Event::ItemCompleted {
            thread_id: thread_id.clone(),
            turn_id: rein_protocol::TurnId::new("turn_page"),
            item: rein_protocol::Item::Message {
                item_id: format!("item-{index}"),
                role: rein_protocol::MessageRole::User,
                text: "p".repeat(text_bytes),
                attachments: Vec::new(),
            },
            at: None,
        }
    }

    /// The page boundaries the pre-SQL pager produced, for comparison.
    fn old_pages(events: &[WireEvent], budget: usize) -> Vec<(Vec<u64>, bool)> {
        let mut pages = Vec::new();
        let mut after = 0;
        loop {
            let rest: Vec<&WireEvent> = events.iter().filter(|event| event.seq > after).collect();
            if rest.is_empty() {
                break;
            }
            let mut used: usize = 0;
            let mut cut = rest.len();
            for (index, event) in rest.iter().enumerate() {
                let size = serde_json::to_string(&event.event)
                    .map(|text| text.len())
                    .unwrap_or_default();
                if index > 0 && used.saturating_add(size) > budget {
                    cut = index;
                    break;
                }
                used = used.saturating_add(size);
            }
            let more = cut < rest.len();
            let page: Vec<u64> = rest[..cut].iter().map(|event| event.seq).collect();
            after = *page.last().expect("a page is never empty");
            pages.push((page, more));
            if !more {
                break;
            }
        }
        pages
    }

    /// Reads one page and counts the SQLite VM steps it ran.
    ///
    /// The journal's pool holds a single connection, so a progress handler set
    /// on it is the connection the page query runs on. `num_ops = 1` invokes
    /// the handler for every virtual-machine instruction; counting the calls
    /// counts the work, not the rows the statement happened to return.
    async fn page_with_steps(
        journal: &SqliteJournal,
        thread_id: &ThreadId,
        after: u64,
        max_events: usize,
        max_bytes: usize,
    ) -> (WirePage, usize) {
        let guard = PAGE_VM_STEPS_GUARD.lock().await;
        PAGE_VM_STEPS.store(0, Ordering::SeqCst);
        {
            let mut connection = journal.pool.acquire().await.expect("connection");
            let mut handle = connection.lock_handle().await.expect("handle");
            handle.set_progress_handler(1, || {
                PAGE_VM_STEPS.fetch_add(1, Ordering::Relaxed);
                // `true` continues the statement; `false` would interrupt it.
                true
            });
        }
        let page = journal
            .read_wire_page(thread_id, after, max_events, max_bytes)
            .await
            .expect("page");
        let steps = PAGE_VM_STEPS.load(Ordering::SeqCst);
        {
            let mut connection = journal.pool.acquire().await.expect("connection");
            let mut handle = connection.lock_handle().await.expect("handle");
            handle.remove_progress_handler();
        }
        drop(guard);
        (page, steps)
    }

    /// The largest single allocation SQLite has made since the last reset.
    ///
    /// `SQLITE_STATUS_MALLOC_SIZE` is 5. Reading a row's text needs a buffer as
    /// large as the row; a walk that only measures it with `octet_length` does
    /// not. The counter is global, so the caller holds `PAGE_VM_STEPS_GUARD`
    /// while measuring and no other test is inserting a large event.
    fn sqlite_largest_allocation(reset: bool) -> i64 {
        unsafe extern "C" {
            fn sqlite3_status64(
                op: std::os::raw::c_int,
                current: *mut i64,
                highwater: *mut i64,
                reset: std::os::raw::c_int,
            ) -> std::os::raw::c_int;
        }
        const SQLITE_STATUS_MALLOC_SIZE: std::os::raw::c_int = 5;
        let mut current = 0;
        let mut highwater = 0;
        unsafe {
            sqlite3_status64(
                SQLITE_STATUS_MALLOC_SIZE,
                &mut current,
                &mut highwater,
                i32::from(reset),
            );
        }
        highwater
    }

    #[tokio::test]
    async fn a_thread_with_gaps_pages_where_the_old_pager_did() {
        const PAGE: usize = 64 * 1024;
        let journal = SqliteJournal::in_memory().await.unwrap();
        let first = ThreadId::new("th_gaps_a");
        let second = ThreadId::new("th_gaps_b");
        journal.upsert_thread(&meta("th_gaps_a")).await.unwrap();
        journal.upsert_thread(&meta("th_gaps_b")).await.unwrap();
        // Both threads share one AUTOINCREMENT sequence, as real threads do,
        // so each thread's own seqs have gaps wherever the other wrote.
        for index in 0..60 {
            let thread_id = if index % 2 == 0 { &first } else { &second };
            journal
                .append_wire(thread_id, &[page_event(thread_id, index, 4 * 1024 + index)])
                .await
                .unwrap();
        }
        // A deleted row leaves a second kind of hole, deeper than a single
        // missing neighbour, that `seq + 1` stepping cannot cross.
        let before_delete = journal.read_wire_since(&first, 0).await.unwrap();
        let removed = before_delete[10].seq;
        sqlx::query("DELETE FROM daemon_wire_events WHERE thread_id = ? AND seq = ?")
            .bind(first.as_str())
            .bind(removed as i64)
            .execute(&journal.pool)
            .await
            .unwrap();

        let all = journal.read_wire_since(&first, 0).await.unwrap();
        assert!(
            all.iter().any(|event| event.seq > removed),
            "events continue after the deleted row"
        );
        assert!(
            all.windows(2).any(|pair| pair[1].seq > pair[0].seq + 1),
            "the thread's seqs are not contiguous"
        );
        let expected = old_pages(&all, PAGE);

        let mut after = 0;
        let mut actual = Vec::new();
        loop {
            let page = journal
                .read_wire_page(&first, after, 4096, PAGE)
                .await
                .unwrap();
            assert!(!page.events.is_empty(), "a non-final page is never empty");
            let seqs: Vec<u64> = page.events.iter().map(|event| event.seq).collect();
            after = *seqs.last().unwrap();
            actual.push((seqs, page.more));
            if !page.more {
                break;
            }
        }
        assert_eq!(actual, expected, "pages and cursors match the old pager");
    }

    #[tokio::test]
    async fn a_page_takes_the_event_that_exactly_fills_its_budget() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = ThreadId::new("th_exact");
        journal.upsert_thread(&meta("th_exact")).await.unwrap();
        journal
            .append_wire(
                &thread_id,
                &[
                    page_event(&thread_id, 0, 6 * 1024),
                    page_event(&thread_id, 1, 5 * 1024),
                    page_event(&thread_id, 2, 6 * 1024),
                ],
            )
            .await
            .unwrap();

        // The budget counts the stored text, so read those exact lengths: the
        // first two events have to fit it to the byte.
        let stored: Vec<i64> = sqlx::query_scalar(
            "SELECT length(CAST(event_json AS BLOB)) FROM daemon_wire_events
              WHERE thread_id = ? ORDER BY seq",
        )
        .bind(thread_id.as_str())
        .fetch_all(&journal.pool)
        .await
        .unwrap();
        let budget = (stored[0] + stored[1]) as usize;
        let page = journal
            .read_wire_page(&thread_id, 0, 4096, budget)
            .await
            .unwrap();
        assert_eq!(
            page.events.len(),
            2,
            "an event that exactly fills the remaining budget is included"
        );
        assert!(page.more, "the third event does not fit");
    }

    /// A thread whose transcript events are interleaved with whole summaries,
    /// as the daemon writes them: one after almost every change.
    async fn thread_with_summaries(
        journal: &SqliteJournal,
        id: &str,
        transcript: usize,
        text_bytes: usize,
    ) -> ThreadId {
        let thread_id = ThreadId::new(id);
        journal.upsert_thread(&meta(id)).await.unwrap();
        let mut events = vec![summary_for(thread_id.as_str(), "entry")];
        for index in 0..transcript {
            events.push(page_event(&thread_id, index, text_bytes));
            events.push(summary_for(thread_id.as_str(), "entry"));
            events.push(summary_for(thread_id.as_str(), "entry"));
        }
        journal.append_wire(&thread_id, &events).await.unwrap();
        thread_id
    }

    /// Every page of a transcript read, as a client asks for it.
    async fn transcript_pages(
        journal: &SqliteJournal,
        thread_id: &ThreadId,
        budget: usize,
    ) -> Vec<TranscriptPage> {
        let mut pages = Vec::new();
        let mut after = 0;
        loop {
            let page = journal
                .read_transcript_page(thread_id, after, 4096, budget)
                .await
                .unwrap();
            after = page.through.unwrap_or(after);
            let more = page.more;
            pages.push(page);
            assert!(pages.len() < 1000, "the pages must end");
            if !more {
                return pages;
            }
        }
    }

    #[tokio::test]
    async fn a_transcript_page_leaves_summaries_out_and_pays_nothing_for_them() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = thread_with_summaries(&journal, "th_transcript", 6, 1024).await;
        let all = journal.read_wire_since(&thread_id, 0).await.unwrap();
        let last = all.last().unwrap().seq;
        let wanted: Vec<u64> = all
            .iter()
            .filter(|event| !is_summary_event(&event.event))
            .map(|event| event.seq)
            .collect();

        // One page holds the whole transcript although the summaries alone
        // would pass the budget.
        let budget = 8 * 1024;
        let summaries: usize = all
            .iter()
            .filter(|event| is_summary_event(&event.event))
            .map(|event| serde_json::to_string(&event.event).unwrap().len())
            .sum();
        assert!(summaries > budget, "{summaries} bytes of summaries");
        let pages = transcript_pages(&journal, &thread_id, budget).await;
        assert_eq!(pages.len(), 1, "summaries cost nothing against the budget");
        let seqs: Vec<u64> = pages[0].events.iter().map(|event| event.seq).collect();
        assert_eq!(seqs, wanted);
        assert_eq!(
            pages[0].through,
            Some(last),
            "the page covers the summaries after its last kept event"
        );
        assert!(!pages[0].more);
    }

    #[tokio::test]
    async fn transcript_pages_deliver_every_event_once() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = thread_with_summaries(&journal, "th_transcript_pages", 12, 3 * 1024).await;
        let all = journal.read_wire_since(&thread_id, 0).await.unwrap();
        let wanted: Vec<u64> = all
            .iter()
            .filter(|event| !is_summary_event(&event.event))
            .map(|event| event.seq)
            .collect();
        let pages = transcript_pages(&journal, &thread_id, 8 * 1024).await;
        assert!(pages.len() > 1, "a small budget pages the transcript");
        let got: Vec<u64> = pages
            .iter()
            .flat_map(|page| page.events.iter().map(|event| event.seq))
            .collect();
        assert_eq!(got, wanted, "every transcript event, once, in order");
        for page in &pages {
            assert!(!page.events.is_empty(), "no page is only summaries");
        }
    }

    #[tokio::test]
    async fn a_transcript_page_of_only_summaries_still_moves_on() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = ThreadId::new("th_only_summaries");
        journal
            .upsert_thread(&meta("th_only_summaries"))
            .await
            .unwrap();
        let seqs = journal
            .append_wire(
                &thread_id,
                &[
                    summary_for(thread_id.as_str(), "entry"),
                    summary_for(thread_id.as_str(), "entry"),
                ],
            )
            .await
            .unwrap();
        let page = journal
            .read_transcript_page(&thread_id, 0, 4096, 1024)
            .await
            .unwrap();
        assert!(page.events.is_empty());
        assert_eq!(page.through, seqs.last().copied());
        assert!(!page.more);

        let empty = journal
            .read_transcript_page(&thread_id, page.through.unwrap(), 4096, 1024)
            .await
            .unwrap();
        assert_eq!(empty.through, None, "nothing after the last summary");
        assert!(!empty.more);
    }

    #[tokio::test]
    async fn a_page_stops_at_its_byte_budget() {
        const PAGE: usize = 25 * 1024;
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = ThreadId::new("th_budget");
        journal.upsert_thread(&meta("th_budget")).await.unwrap();
        journal
            .append_wire(
                &thread_id,
                &[
                    page_event(&thread_id, 0, 10 * 1024),
                    page_event(&thread_id, 1, 10 * 1024),
                    page_event(&thread_id, 2, 10 * 1024),
                ],
            )
            .await
            .unwrap();

        let page = journal
            .read_wire_page(&thread_id, 0, 4096, PAGE)
            .await
            .unwrap();
        let used: usize = page
            .events
            .iter()
            .map(|event| serde_json::to_string(&event.event).unwrap().len())
            .sum();
        assert_eq!(
            page.events.len(),
            2,
            "the third event would pass the budget"
        );
        assert!(used <= PAGE, "{used} bytes fit in {PAGE}");
        assert!(page.more, "the rest follows in another page");

        // An event larger than the whole budget still arrives whole.
        let oversized = journal
            .read_wire_page(&thread_id, 0, 4096, 1024)
            .await
            .unwrap();
        assert_eq!(oversized.events.len(), 1);
        assert_eq!(oversized.events[0].seq, page.events[0].seq);
        assert!(oversized.more);

        // The budget counts the serialized bytes, not characters: this event
        // is about 25 KiB but only 6,340 characters, so a character budget
        // would wrongly let a second one in.
        let wide = ThreadId::new("th_wide");
        journal.upsert_thread(&meta("th_wide")).await.unwrap();
        journal
            .append_wire(
                &wide,
                &[
                    Event::ItemCompleted {
                        thread_id: wide.clone(),
                        turn_id: rein_protocol::TurnId::new("turn_page"),
                        item: rein_protocol::Item::Message {
                            item_id: "wide-0".into(),
                            role: rein_protocol::MessageRole::User,
                            text: "🙂".repeat(6_340),
                            attachments: Vec::new(),
                        },
                        at: None,
                    },
                    page_event(&wide, 1, 1),
                ],
            )
            .await
            .unwrap();
        let wide_page = journal.read_wire_page(&wide, 0, 4096, PAGE).await.unwrap();
        assert_eq!(
            wide_page.events.len(),
            1,
            "one ~25 KiB event fills the page even though it is few characters"
        );
    }

    #[tokio::test]
    async fn the_page_query_reads_only_one_page() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = ThreadId::new("th_rows");
        journal.upsert_thread(&meta("th_rows")).await.unwrap();
        let mut wire = Vec::new();
        for index in 0..200 {
            wire.push(page_event(&thread_id, index, 1024));
        }
        journal.append_wire(&thread_id, &wire).await.unwrap();

        let (page, page_steps) = page_with_steps(&journal, &thread_id, 0, 4096, 8 * 1024).await;
        assert!(
            page.events.len() < 200,
            "the page is a small prefix, not the whole thread"
        );
        assert!(page.more);

        // The whole thread in one page, as the measure of a full walk. The
        // paged query must cost a small fraction of it: a walk that scanned
        // the thread and trimmed with an outer LIMIT costs nearly as much.
        let (all, all_steps) = page_with_steps(&journal, &thread_id, 0, 4096, 1024 * 1024).await;
        assert_eq!(all.events.len(), 200);
        assert!(
            page_steps.saturating_mul(5) < all_steps,
            "{page_steps} VM steps for a {} event page, {all_steps} for all 200",
            page.events.len()
        );
    }

    #[tokio::test]
    async fn a_page_that_ends_at_the_last_event_has_nothing_more() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = ThreadId::new("th_last");
        journal.upsert_thread(&meta("th_last")).await.unwrap();
        journal
            .append_wire(
                &thread_id,
                &[
                    page_event(&thread_id, 0, 1024),
                    page_event(&thread_id, 1, 1024),
                ],
            )
            .await
            .unwrap();

        // A budget that carries both events: the walk ends with the thread, so
        // no lookahead row and no `more`.
        let page = journal
            .read_wire_page(&thread_id, 0, 4096, 4 * 1024)
            .await
            .unwrap();
        assert_eq!(page.events.len(), 2);
        assert!(!page.more, "nothing follows the last event");

        // The same two events split by a one-event budget: the page always has
        // its first event and `more` is true, never an empty page with more.
        let page = journal
            .read_wire_page(&thread_id, 0, 4096, 1)
            .await
            .unwrap();
        assert_eq!(page.events.len(), 1, "the oversized event is carried whole");
        assert!(page.more, "the second event follows");
    }

    #[tokio::test]
    async fn the_row_cap_stops_the_walk_instead_of_trimming_it() {
        const EVENTS: usize = 5_000;
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = ThreadId::new("th_cap");
        journal.upsert_thread(&meta("th_cap")).await.unwrap();
        let mut wire = Vec::new();
        for index in 0..EVENTS {
            wire.push(page_event(&thread_id, index, 8));
        }
        journal.append_wire(&thread_id, &wire).await.unwrap();

        let (page, page_steps) = page_with_steps(&journal, &thread_id, 0, 100, 256 * 1024).await;
        assert_eq!(page.events.len(), 100, "the cap fills the page");
        assert!(page.more, "the rest follows");

        let (all, all_steps) =
            page_with_steps(&journal, &thread_id, 0, EVENTS, 16 * 1024 * 1024).await;
        assert_eq!(all.events.len(), EVENTS);
        assert!(
            page_steps.saturating_mul(5) < all_steps,
            "{page_steps} VM steps to page 100 of {EVENTS}, {all_steps} for all {EVENTS}"
        );
    }

    #[tokio::test]
    async fn a_lookahead_row_returns_only_its_flag() {
        const BIG: usize = 32 * 1024 * 1024;
        // The allocation counter is process-wide, and this is the only test
        // that writes an event this large.
        let guard = PAGE_VM_STEPS_GUARD.lock().await;
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = ThreadId::new("th_lookahead");
        journal.upsert_thread(&meta("th_lookahead")).await.unwrap();
        journal
            .append_wire(
                &thread_id,
                &[
                    page_event(&thread_id, 0, 16),
                    page_event(&thread_id, 1, BIG),
                ],
            )
            .await
            .unwrap();

        sqlite_largest_allocation(true);
        // Both the backward scan and the lookahead visit the big row.
        // Neither may read its payload to decide where the page ends.
        assert_eq!(
            journal
                .tail_cut(&thread_id, 0, None, 1, None)
                .await
                .unwrap(),
            None
        );
        let followed = HashSet::from([thread_id.clone()]);
        let gap = journal
            .global_gap(
                0,
                2,
                10,
                Some(FollowedThreads {
                    threads: &followed,
                    max_scanned: 10,
                }),
            )
            .await
            .unwrap();
        assert_eq!(gap.events, 2);
        assert!(gap.bytes > BIG as u64);
        let rows = journal
            .page_rows(&thread_id, 0, 4096, 256 * 1024, false)
            .await
            .unwrap();
        let largest_allocation = sqlite_largest_allocation(false);
        assert_eq!(rows.len(), 2, "the page and the row that ended it");
        assert!(!rows[0].stopped);
        assert!(rows[1].stopped);
        assert_eq!(
            rows[1].event_json, None,
            "the rejected row is only a flag, not its 32 MiB body"
        );
        let fetched: usize = rows
            .iter()
            .filter_map(|row| row.event_json.as_ref())
            .map(String::len)
            .sum();
        assert!(
            fetched < 1024 * 1024,
            "the page fetched {fetched} bytes: the 32 MiB lookahead body was read into the answer"
        );
        assert!(
            largest_allocation < 4 * 1024 * 1024,
            "the walk made a {largest_allocation}-byte allocation: it read the 32 MiB lookahead body"
        );
        drop(guard);
    }

    #[tokio::test]
    async fn claims_written_before_kinds_were_stored_are_classified_on_upgrade() {
        let dir = tempfile::tempdir().expect("dir");
        let database = dir.path().join("old.db");
        let pool = SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&database)
                .create_if_missing(true),
        )
        .await
        .expect("old database");
        sqlx::query(
            "CREATE TABLE daemon_imported_sources (
                source_key  TEXT PRIMARY KEY,
                thread_id   TEXT NOT NULL,
                path        TEXT NOT NULL,
                imported_at TEXT NOT NULL
            )",
        )
        .execute(&pool)
        .await
        .expect("old claims table");
        let path_key = format!("codex:path:/tmp/a.jsonl:42:{}", "a".repeat(64));
        let claims = [
            ("claude_code:abc", "/tmp/abc.jsonl"),
            ("claude_code:path:/tmp/legacy.jsonl", "/tmp/legacy.jsonl"),
            // An old session id that itself began with `session:`.
            ("claude_code:session:old-id", "/tmp/old.jsonl"),
            (path_key.as_str(), "/tmp/a.jsonl"),
        ];
        for (key, path) in claims {
            sqlx::query(
                "INSERT INTO daemon_imported_sources
                    (source_key, thread_id, path, imported_at)
                 VALUES (?, 'th_old', ?, '2026-11-20T10:00:00Z')",
            )
            .bind(key)
            .bind(path)
            .execute(&pool)
            .await
            .expect("old claim");
        }
        pool.close().await;

        let journal = SqliteJournal::connect(&database).await.expect("upgrade");
        let mut keys: Vec<String> = journal
            .list_imported_sources()
            .await
            .unwrap()
            .into_iter()
            .map(|record| record.key)
            .collect();
        keys.sort();
        assert_eq!(
            keys,
            vec![
                "claude_code:session:abc".to_owned(),
                "claude_code:session:path:/tmp/legacy.jsonl".to_owned(),
                "claude_code:session:session:old-id".to_owned(),
                path_key.clone(),
            ]
        );

        // The upgrade is marked, so opening the database again classifies
        // nothing a second time.
        drop(journal);
        let journal = SqliteJournal::connect(&database).await.expect("reopen");
        let mut again: Vec<String> = journal
            .list_imported_sources()
            .await
            .unwrap()
            .into_iter()
            .map(|record| record.key)
            .collect();
        again.sort();
        assert_eq!(again, keys);
    }

    #[tokio::test]
    async fn an_append_between_the_page_and_its_answer_keeps_the_snapshot() {
        let dir = tempfile::tempdir().expect("dir");

        let database = dir.path().join("events.db");
        let journal = SqliteJournal::connect(&database).await.unwrap();
        let thread_id = ThreadId::new("th_between");
        journal.upsert_thread(&meta("th_between")).await.unwrap();
        journal
            .append_wire(&thread_id, &[page_event(&thread_id, 0, 8)])
            .await
            .unwrap();
        let cursor = journal
            .read_wire_since(&thread_id, 0)
            .await
            .unwrap()
            .last()
            .expect("first event")
            .seq;
        // Another thread on the same journal, so a read of it must leave the
        // hook armed too.
        let other = ThreadId::new("th_between_other");
        journal
            .upsert_thread(&meta("th_between_other"))
            .await
            .unwrap();
        journal
            .append_wire(&other, &[page_event(&other, 0, 8)])
            .await
            .unwrap();

        // A second connection writes just before the read answers, where the
        // old two-statement pager ran its `more` probe.
        let writer = SqliteJournal::connect(&database).await.unwrap();
        page_hook::set(page_hook::Between {
            reader: journal.test_instance(),
            journal: writer.clone(),
            thread_id: thread_id.clone(),
            events: vec![page_event(&thread_id, 1, 8)],
        });

        // A read on another journal leaves the arm in place.
        writer
            .read_wire_page(&thread_id, cursor, 4096, 256 * 1024)
            .await
            .unwrap();
        assert_eq!(
            journal.read_wire_since(&thread_id, 0).await.unwrap().len(),
            1,
            "another journal's read fired the hook"
        );

        // A read of another thread on the intended journal leaves it in place.
        journal
            .read_wire_page(&other, 0, 4096, 256 * 1024)
            .await
            .unwrap();
        assert_eq!(
            journal.read_wire_since(&thread_id, 0).await.unwrap().len(),
            1,
            "another thread's read fired the hook"
        );

        let page = journal
            .read_wire_page(&thread_id, cursor, 4096, 256 * 1024)
            .await
            .unwrap();
        assert!(
            page.events.is_empty(),
            "the page was taken before the append"
        );
        assert!(
            !page.more,
            "an empty page must not promise more at an unchanged cursor"
        );

        // The appended event is still there, in the next page.
        let next = journal
            .read_wire_page(&thread_id, cursor, 4096, 256 * 1024)
            .await
            .unwrap();
        assert_eq!(next.events.len(), 1, "the append is not lost");
        assert!(!next.more);
    }

    /// A page of rows written before `at` existed.
    ///
    /// Their stored text omits `at`, so re-serializing them adds `"at":null`.
    /// That makes the page boundary land elsewhere than the pre-SQL pager's
    /// did, but every event still arrives exactly once and in order.
    #[tokio::test]
    async fn a_legacy_page_may_differ_but_delivers_every_event_once() {
        const BUDGET: usize = 256 * 1024;
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = ThreadId::new("th_legacy");

        // Two rows whose stored text exactly fills the budget between them.
        let mut seqs = Vec::new();
        for (index, target) in [BUDGET / 2, BUDGET / 2].into_iter().enumerate() {
            let mut value = serde_json::json!({
                "type": "item_completed",
                "thread_id": thread_id.as_str(),
                "turn_id": "turn_page",
                "item": {
                    "kind": "message",
                    "item_id": format!("legacy-{index}"),
                    "role": "user",
                    "text": "",
                    "attachments": [],
                },
            });
            let empty = value.to_string().len();
            value["item"]["text"] = serde_json::Value::String("l".repeat(target - empty));
            let text = value.to_string();
            assert_eq!(text.len(), target, "the row is exactly the target size");
            let seq: i64 = sqlx::query_scalar(
                "INSERT INTO daemon_wire_events (thread_id, event_json, recorded_at)
                 VALUES (?, ?, '2026-11-20T10:00:00Z') RETURNING seq",
            )
            .bind(thread_id.as_str())
            .bind(text)
            .fetch_one(&journal.pool)
            .await
            .unwrap();
            seqs.push(seq as u64);
        }

        let all = journal.read_wire_since(&thread_id, 0).await.unwrap();
        let before = old_pages(&all, BUDGET);
        assert_eq!(before.len(), 2, "the old pager split the two rows");
        assert_eq!(before[0].0, vec![seqs[0]], "one event in the first page");
        assert!(before[0].1, "the old pager had more to send");

        let page = journal
            .read_wire_page(&thread_id, 0, 4096, BUDGET)
            .await
            .unwrap();
        assert_eq!(
            page.events
                .iter()
                .map(|event| event.seq)
                .collect::<Vec<_>>(),
            seqs,
            "the stored-byte budget carries both rows in one page"
        );
        assert!(!page.more, "nothing is left after the page");
        let serialized: usize = page
            .events
            .iter()
            .map(|event| serde_json::to_string(&event.event).unwrap().len())
            .sum();
        assert!(
            serialized > BUDGET,
            "the re-serialized page ({serialized}) passes the stored-byte budget"
        );

        // Walking a smaller budget delivers every event exactly once, in
        // order, with an exact `more` each time.
        let mut after = 0;
        let mut walked = Vec::new();
        loop {
            let page = journal
                .read_wire_page(&thread_id, after, 4096, BUDGET / 2)
                .await
                .unwrap();
            assert!(!page.events.is_empty(), "a page with more is never empty");
            walked.extend(page.events.iter().map(|event| event.seq));
            after = *walked.last().unwrap();
            if !page.more {
                break;
            }
        }
        assert_eq!(walked, seqs, "every legacy event arrives once, in order");
    }

    fn outcome_repo() -> ForgeRepoRef {
        ForgeRepoRef {
            forge: ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "rein".into(),
            repo: "api".into(),
        }
    }

    /// Writes `daemon_pr_links` as #41 created it (before the cached outcome
    /// columns), with one link in it.
    async fn old_pr_links_schema(database: &std::path::Path) {
        let pool = SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(database)
                .create_if_missing(true),
        )
        .await
        .expect("old database");
        sqlx::query(
            "CREATE TABLE daemon_pr_links (
                thread_id  TEXT NOT NULL,
                account_id TEXT NOT NULL,
                forge      TEXT NOT NULL,
                base_url   TEXT NOT NULL,
                owner      TEXT NOT NULL,
                repo       TEXT NOT NULL,
                number     INTEGER NOT NULL,
                linked_at  TEXT NOT NULL,
                PRIMARY KEY (thread_id, forge, base_url, owner, repo, number)
            )",
        )
        .execute(&pool)
        .await
        .expect("old links table");
        sqlx::query(
            "INSERT INTO daemon_pr_links
                (thread_id, account_id, forge, base_url, owner, repo, number, linked_at)
             VALUES ('th_old', 'acct_1', 'github', 'https://github.com', 'rein', 'api', 7,
                     '2026-11-20T10:00:00+00:00')",
        )
        .execute(&pool)
        .await
        .expect("old link");
        pool.close().await;
    }

    #[tokio::test]
    async fn pr_link_outcome_columns_are_added_to_an_existing_database() {
        let dir = tempfile::tempdir().expect("dir");
        let database = dir.path().join("old.db");
        old_pr_links_schema(&database).await;

        let journal = SqliteJournal::connect(&database).await.expect("upgrade");
        let thread_id = ThreadId::new("th_old");
        let links = journal.pr_links_for_thread(&thread_id).await.unwrap();
        assert_eq!(links.len(), 1);
        assert_eq!(links[0].outcome, None, "an old link has no cached outcome");

        let checked = DateTime::parse_from_rfc3339("2026-11-21T10:05:00Z")
            .unwrap()
            .with_timezone(&Utc);
        let merged = PrLinkOutcome {
            state: PrLinkEnd::Merged,
            merged_at: Some(checked - chrono::Duration::minutes(5)),
            closed_at: None,
            checked_at: checked,
        };
        journal
            .set_pr_link_outcome(&thread_id, &outcome_repo(), 7, Some(&merged))
            .await
            .unwrap();
        let links = journal.pr_links_for_thread(&thread_id).await.unwrap();
        assert_eq!(links[0].outcome, Some(merged));
        let by_pr = journal.pr_links_for_pr(&outcome_repo(), 7).await.unwrap();
        assert_eq!(by_pr[0].outcome, Some(merged));

        // A reopen clears it again.
        journal
            .set_pr_link_outcome(&thread_id, &outcome_repo(), 7, None)
            .await
            .unwrap();
        let links = journal.pr_links_for_thread(&thread_id).await.unwrap();
        assert_eq!(links[0].outcome, None);
        drop(journal);

        // Opening the upgraded database again changes nothing.
        let journal = SqliteJournal::connect(&database).await.expect("reopen");
        assert_eq!(
            journal.pr_links_for_thread(&thread_id).await.unwrap().len(),
            1
        );
    }

    #[tokio::test]
    async fn an_unreadable_cached_outcome_reads_as_never_checked() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = ThreadId::new("th_one");
        journal
            .upsert_pr_link(&PrLinkRecord {
                thread_id: thread_id.clone(),
                account_id: "acct_1".into(),
                repo: outcome_repo(),
                number: 7,
                linked_at: Utc::now(),
                outcome: None,
            })
            .await
            .unwrap();
        sqlx::query("UPDATE daemon_pr_links SET state = 'reopened', checked_at = 'now'")
            .execute(&journal.pool)
            .await
            .unwrap();
        let links = journal.pr_links_for_thread(&thread_id).await.unwrap();
        assert_eq!(links[0].outcome, None);
    }

    #[tokio::test]
    async fn an_unparsable_pr_link_timestamp_is_a_journal_error() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread_id = ThreadId::new("th_one");
        journal
            .upsert_pr_link(&PrLinkRecord {
                thread_id: thread_id.clone(),
                account_id: "acct_1".into(),
                repo: ForgeRepoRef {
                    forge: ForgeKind::GitHub,
                    base_url: "https://github.com".into(),
                    owner: "rein".into(),
                    repo: "api".into(),
                },
                number: 7,
                linked_at: Utc::now(),
                outcome: None,
            })
            .await
            .unwrap();

        // A row written by a damaged file or an older schema: the timestamp is
        // not RFC 3339. The row is rejected, never silently stamped "now".
        sqlx::query("UPDATE daemon_pr_links SET linked_at = 'not-a-time'")
            .execute(&journal.pool)
            .await
            .unwrap();

        let error = journal
            .pr_links_for_thread(&thread_id)
            .await
            .expect_err("an unparsable linked_at must not be replaced with now");
        assert!(
            matches!(
                error,
                JournalError::Database(sqlx::Error::Protocol(ref message))
                    if message.contains("linked_at")
            ),
            "{error:?}"
        );
    }

    fn subagent_view(
        state: rein_protocol::SubagentState,
        agent_state: rein_protocol::AgentState,
    ) -> rein_protocol::SubagentView {
        rein_protocol::SubagentView {
            subagent_id: SubagentId::new("sa_one"),
            parent_thread_id: ThreadId::new("th_items"),
            child_thread_id: Some(ThreadId::new("th_child")),
            task: "do the thing".into(),
            harness: HarnessKind::Codex,
            host: HostId::new("host_test"),
            model: "test-model".into(),
            isolation: rein_protocol::SubagentIsolation::Shared,
            workspace_path: "/tmp/work".into(),
            branch: None,
            depth: 1,
            state,
            agent_state,
            progress: Default::default(),
            budget: Default::default(),
            context: rein_protocol::SubagentContext::None,
            credential: rein_protocol::SubagentCredential {
                label: "parent".into(),
                shared_with_parent: true,
            },
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
            result: None,
            remote: None,
            nested: None,
            launch: Default::default(),
        }
    }

    /// A thread-only error names the open turn, not the prompt a later message
    /// queued under its own id while the turn was still running.
    #[tokio::test]
    async fn an_error_belongs_to_the_open_turn_not_a_queued_prompt() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_queue");
        let thread_id = one.thread_id.clone();
        let running = rein_protocol::TurnId::new("turn_a");
        let queued = rein_protocol::TurnId::new("turn_b");
        journal
            .append(
                &one,
                &[],
                &[
                    Event::TurnStarted {
                        harness: None,
                        thread_id: thread_id.clone(),
                        turn_id: running.clone(),
                        started_at: Utc::now(),
                    },
                    Event::ItemCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: running.clone(),
                        item: Item::Message {
                            item_id: "item_a".into(),
                            role: rein_protocol::MessageRole::User,
                            text: "the first prompt".into(),
                            attachments: Vec::new(),
                        },
                        at: None,
                    },
                    Event::ItemCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: queued.clone(),
                        item: Item::Message {
                            item_id: "item_b".into(),
                            role: rein_protocol::MessageRole::User,
                            text: "the queued prompt".into(),
                            attachments: Vec::new(),
                        },
                        at: None,
                    },
                    Event::Error {
                        thread_id: Some(thread_id.clone()),
                        message: "the provider failed".into(),
                        hint: None,
                        retryable: true,
                    },
                ],
            )
            .await
            .unwrap();

        let turns = journal.read_journaled_turns(&thread_id).await.unwrap();
        let a = turns
            .iter()
            .find(|turn| turn.turn_id == running)
            .expect("the running turn");
        assert!(
            a.items.iter().any(|item| matches!(
                item,
                JournaledItem::Error { message, .. } if message == "the provider failed"
            )),
            "{:?}",
            a.items
        );
        let b = turns
            .iter()
            .find(|turn| turn.turn_id == queued)
            .expect("the queued turn");
        assert!(
            !b.items.iter().any(|item| matches!(
                item,
                JournaledItem::Error { .. } | JournaledItem::Limit { .. }
            )),
            "a queued prompt must not take the running turn's row: {:?}",
            b.items
        );
    }

    /// An older journal wrote a queued prompt under the running turn. The
    /// reader hands it to the next turn that starts instead of copying it into
    /// the turn it waited behind.
    #[tokio::test]
    async fn an_old_queued_prompt_moves_to_the_turn_it_runs_as() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_legacy");
        let thread_id = one.thread_id.clone();
        let a = rein_protocol::TurnId::new("turn_a");
        let b = rein_protocol::TurnId::new("turn_b");
        journal
            .append(
                &one,
                &[],
                &[
                    Event::TurnStarted {
                        harness: None,
                        thread_id: thread_id.clone(),
                        turn_id: a.clone(),
                        started_at: Utc::now(),
                    },
                    Event::ItemCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: a.clone(),
                        item: Item::Message {
                            item_id: "item_a".into(),
                            role: rein_protocol::MessageRole::User,
                            text: "A prompt".into(),
                            attachments: Vec::new(),
                        },
                        at: None,
                    },
                    // The old live path filed this under the running turn.
                    Event::ItemCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: a.clone(),
                        item: Item::Message {
                            item_id: "item_b".into(),
                            role: rein_protocol::MessageRole::User,
                            text: "B prompt".into(),
                            attachments: Vec::new(),
                        },
                        at: None,
                    },
                    Event::TurnCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: a.clone(),
                        usage: Usage::default(),
                        status: rein_protocol::TurnStatus::Completed,
                        changes: None,
                        goal_continues: false,
                    },
                    Event::TurnStarted {
                        harness: None,
                        thread_id: thread_id.clone(),
                        turn_id: b.clone(),
                        started_at: Utc::now(),
                    },
                    Event::TurnCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: b.clone(),
                        usage: Usage::default(),
                        status: rein_protocol::TurnStatus::Completed,
                        changes: None,
                        goal_continues: false,
                    },
                ],
            )
            .await
            .unwrap();

        let turns = journal.read_journaled_turns(&thread_id).await.unwrap();
        let first = turns.iter().find(|turn| turn.turn_id == a).expect("A");
        let prompts: Vec<&str> = first
            .messages()
            .into_iter()
            .map(|(_, text, _)| text)
            .collect();
        assert_eq!(prompts, vec!["A prompt"], "A owns only its own prompt");
        let second = turns.iter().find(|turn| turn.turn_id == b).expect("B");
        let prompts: Vec<&str> = second
            .messages()
            .into_iter()
            .map(|(_, text, _)| text)
            .collect();
        assert_eq!(prompts, vec!["B prompt"], "B receives the queued prompt");
    }

    /// A subagent row copied from the spawn event keeps the child's final
    /// state, not a permanent "thinking" snapshot.
    #[tokio::test]
    async fn a_delegated_row_keeps_its_final_state() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_items");
        let thread_id = one.thread_id.clone();
        let turn_id = rein_protocol::TurnId::new("turn_one");
        let running = subagent_view(
            rein_protocol::SubagentState::Running,
            rein_protocol::AgentState::Thinking,
        );
        let finished = subagent_view(
            rein_protocol::SubagentState::Completed,
            rein_protocol::AgentState::Done,
        );
        journal
            .append(
                &one,
                &[],
                &[
                    Event::TurnStarted {
                        harness: None,
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        started_at: Utc::now(),
                    },
                    Event::ItemCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        item: Item::Delegated {
                            item_id: "item_delegated_sa_one".into(),
                            subagent_id: SubagentId::new("sa_one"),
                            thread_id: Some(ThreadId::new("th_child")),
                            task: "do the thing".into(),
                            harness: HarnessKind::Codex,
                            host: HostId::new("host_test"),
                            model: "test-model".into(),
                            state: rein_protocol::SubagentState::Running,
                            agent_state: rein_protocol::AgentState::Thinking,
                        },
                        at: None,
                    },
                    Event::SubagentSpawned {
                        parent_thread_id: thread_id.clone(),
                        subagent: running,
                    },
                    Event::SubagentFinished {
                        parent_thread_id: thread_id.clone(),
                        subagent: finished,
                    },
                ],
            )
            .await
            .unwrap();

        let turns = journal.read_journaled_turns(&thread_id).await.unwrap();
        let row = turns[0]
            .items
            .iter()
            .find_map(|item| match item {
                JournaledItem::Item {
                    item:
                        Item::Delegated {
                            state, agent_state, ..
                        },
                    ..
                } => Some((*state, *agent_state)),
                _ => None,
            })
            .expect("the delegated row");
        assert_eq!(
            row,
            (
                rein_protocol::SubagentState::Completed,
                rein_protocol::AgentState::Done
            )
        );
    }

    /// A completion's usage, change set and real status are part of the turn a
    /// fork copies, so its receipt and "N files changed" card are not invented.
    #[tokio::test]
    async fn a_completion_keeps_usage_changes_and_status() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let one = meta("th_items");
        let thread_id = one.thread_id.clone();
        let turn_id = rein_protocol::TurnId::new("turn_one");
        let usage = Usage {
            input_tokens: 12,
            output_tokens: 5,
            cached_input_tokens: 3,
            cache_write_tokens: 0,
            cost_micros: 900,
            duration_ms: 1_500,
            generation_ms: 1_200,
            tps: 4,
        };
        let changes = rein_protocol::FsTurnChanges {
            thread_id: thread_id.clone(),
            turn_id: turn_id.clone(),
            files: vec![rein_protocol::FsTurnFile {
                path: "src/lib.rs".into(),
                added: 4,
                removed: 1,
                before_etag: None,
                after_etag: Some("etag".into()),
                baseline: None,
            }],
            complete: false,
            note: None,
        };
        journal
            .append(
                &one,
                &[],
                &[
                    Event::TurnStarted {
                        harness: None,
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        started_at: Utc::now(),
                    },
                    Event::TurnCompleted {
                        thread_id: thread_id.clone(),
                        turn_id: turn_id.clone(),
                        usage: usage.clone(),
                        status: rein_protocol::TurnStatus::Interrupted,
                        changes: Some(changes.clone()),
                        goal_continues: false,
                    },
                ],
            )
            .await
            .unwrap();

        let turns = journal.read_journaled_turns(&thread_id).await.unwrap();
        assert_eq!(turns[0].usage, Some(usage));
        assert_eq!(turns[0].changes, Some(changes));
        assert_eq!(
            turns[0].status,
            Some(rein_protocol::TurnStatus::Interrupted)
        );
    }

    /// A claim written before `from_queue` existed reads as a queue promotion.
    ///
    /// The older daemon wrote a claim only for prompts it promoted from the
    /// queue, so a missing field must restore the message instead of dropping
    /// it as an ordinary send's already journaled prompt.
    #[test]
    fn a_claim_from_an_older_daemon_reads_back_as_a_queue_promotion() {
        let legacy = serde_json::json!({
            "message": {
                "message_id": "qm_legacy",
                "text": "written by an older daemon",
                "attachments": [],
                "queued_at": "2026-08-24T11:59:00Z",
                "steerable": false,
                "delivery_unknown": false,
                "ceiling": null,
                "grant": null
            },
            "index": 0,
            "turn_id": "turn_legacy",
            "state": "claimed",
            "promoted": true
        });
        let claim: QueuedClaim = serde_json::from_value(legacy).expect("the legacy claim shape");
        assert!(
            claim.from_queue,
            "a claim without from_queue is not a promotion"
        );
        assert!(claim.promoted, "the legacy claim is still a turn's prompt");
        assert_eq!(claim.state, QueuedClaimState::Claimed);
    }
}
