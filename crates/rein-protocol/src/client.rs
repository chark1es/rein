//! Client-to-daemon frames.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};

use crate::blob::BlobRange;
use crate::common::{
    ActivePlacement, ApprovalDecision, DeviceInfo, HarnessKind, RuntimeMode, ThreadFilter,
    ThreadOrderKey, ThreadTab, Topic, WorktreeRequest,
};
use crate::ids::{AttachmentId, DeviceId, HostId, TerminalId, ThreadId, TurnId};

/// One request sent by a client.
///
/// `id` is chosen by the client and echoed verbatim in
/// [`crate::ServerFrame::Response`]. Requests are idempotent where a retry is
/// possible, so a duplicate `id` returns the stored result rather than
/// executing twice (ADR-003).
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
pub struct ClientFrame {
    /// Client-chosen request sequence number.
    #[ts(type = "number")]
    pub id: u64,
    /// The request body.
    pub body: ClientRequest,
}

/// What to do with one queued message.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum QueueAction {
    /// Replace its text and attachments, keeping its place in the queue.
    Edit {
        /// New text.
        text: String,
        /// Replacement attachments, uploaded before this request.
        #[serde(default)]
        attachments: Vec<AttachmentId>,
    },
    /// Drop it from the queue.
    Remove,
    /// Swap it with its neighbour.
    Move {
        /// Which way it moves.
        direction: QueueDirection,
    },
    /// Deliver it now: steer into the running turn when the harness can, else
    /// move it to the front of the queue.
    SendNow {
        /// The turn the client saw running when it asked, when one was.
        ///
        /// The daemon steers only into that turn: one that already ended, or
        /// whose first prompt it has not accepted yet, moves the message to the
        /// front instead of catching a turn the person did not mean.
        #[serde(default)]
        turn_id: Option<TurnId>,
    },
    /// Steer it into the running turn, refusing rather than queuing it.
    Steer {
        /// The turn the client saw running when it asked.
        ///
        /// A stale turn is refused rather than steered into whatever turn runs
        /// now.
        #[serde(default)]
        turn_id: Option<TurnId>,
    },
}

/// Which way a queued message moves.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum QueueDirection {
    /// Toward the front of the queue.
    Up,
    /// Toward the back of the queue.
    Down,
}

/// Everything a client can ask a daemon to do.
///
/// The daemon answers a request whose feature is not enabled on this host with
/// [`crate::ProtoErrorCode::Unsupported`] and a hint, and a request the wire
/// contract carries but this build does not implement with
/// [`crate::ProtoErrorCode::NotImplemented`].
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize, TS)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum ClientRequest {
    /// Open the connection and authenticate a device.
    Hello {
        /// Wire protocol version the client speaks.
        protocol_version: u32,
        /// Identity of the connecting device.
        device: DeviceInfo,
    },
    /// List hosts reachable by this daemon.
    ListHosts,
    /// List threads, optionally filtered.
    ListThreads {
        /// Filter to apply.
        filter: ThreadFilter,
    },
    /// Inspect saved threads that failed to load.
    ListDamagedThreads,
    /// Read the recoverable transcript without changing the journal.
    ExportDamagedThread {
        /// Reserved thread id.
        thread_id: ThreadId,
        /// Resume after this sequence.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        after_seq: Option<u64>,
    },
    /// Validate the saved thread again without running it.
    RetryDamagedThread {
        /// Reserved thread id.
        thread_id: ThreadId,
    },
    /// Search every thread's messages and linked pull requests (ADR-110).
    ///
    /// Titles, branches and projects are in the summaries a client already
    /// holds; this covers what is not. The daemon walks completed messages
    /// newest first and stops at `limit` threads or a bounded number of
    /// messages, whichever comes first; ask again with `next_before_seq` for
    /// older matches. Only a daemon that reports `hello.thread_search`
    /// understands it.
    SearchThreads {
        /// What the person typed: words that must all appear, and
        /// `"exact phrases"` in double quotes.
        query: String,
        /// Continue with messages older than this sequence.
        #[serde(default)]
        #[ts(optional, type = "number")]
        before_seq: Option<u64>,
        /// Maximum message hits. Linked pull requests are additional.
        #[serde(default)]
        #[ts(optional)]
        limit: Option<u32>,
    },
    /// Fetch one thread and its event stream after `since_seq`.
    GetThread {
        /// Thread to fetch.
        thread_id: ThreadId,
        /// Last sequence number the client has already applied.
        #[ts(type = "number")]
        since_seq: u64,
        /// Leave `thread_upserted` events out of the replay.
        ///
        /// Each one is a whole [`crate::ThreadSummary`], written on every
        /// change to the thread, and the answer already carries the current
        /// summary. A client that folds only the transcript asks for this to
        /// cut most of the bytes a long thread sends (ADR-101). `next_seq`
        /// still moves past the events left out. A daemon that predates the
        /// field ignores it and sends them, so a client must still accept
        /// them.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        skip_summaries: bool,
        /// Read only the newest this many turns (ADR-229).
        ///
        /// The answer starts at a point where no turn was running, at or
        /// after `since_seq`, and its `earlier` names the sequence older
        /// events end below. Only a daemon whose `hello` reports
        /// `thread_tail` reads it; an older one sends the whole range.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        tail_turns: Option<u32>,
        /// Read only events below this sequence (ADR-229): a page of older
        /// turns, with `tail_turns`, or the rest of one, from `since_seq`.
        /// Only a daemon whose `hello` reports `thread_tail` reads it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        before_seq: Option<u64>,
    },
    /// Create a thread and enqueue its first turn.
    CreateThread {
        /// Host that runs the harness.
        host: HostId,
        /// Harness adapter to use.
        harness: HarnessKind,
        /// Configured ACP agent instance when `harness` is
        /// [`HarnessKind::Acp`]; ignored by built-in harnesses.
        #[serde(default)]
        agent_id: Option<String>,
        /// Absolute workspace path on the host.
        workspace_path: String,
        /// Model slug.
        model: String,
        /// First user prompt.
        prompt: String,
        /// Attachments uploaded before this request.
        attachments: Vec<AttachmentId>,
        /// Permission autonomy for the whole thread.
        #[serde(default)]
        runtime_mode: RuntimeMode,
        /// Reasoning effort in the harness's own vocabulary, when it has one.
        #[serde(default)]
        reasoning_effort: Option<String>,
        /// Ask for the harness's fast tier, where one exists (Codex).
        #[serde(default)]
        fast: bool,
        /// Run in an isolated git worktree, optionally naming the branch.
        #[serde(default)]
        worktree: Option<WorktreeRequest>,
        /// Start the new worktree's branch from the remote's default branch.
        ///
        /// The daemon fetches the remote first (the current branch's remote,
        /// else `origin`, else the only remote) and branches from the fresh
        /// remote-tracking commit, so the thread starts on what is published
        /// now rather than on whatever the local checkout last pulled. Only a
        /// worktree on a new branch uses it: a local thread runs in the
        /// project's own checkout, and an existing branch keeps its history.
        /// A remote that is missing or cannot be reached is refused with
        /// [`crate::ProtoErrorCode::OriginUnavailable`]; nothing is created.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        start_from_origin: bool,
        /// Start a chat: a thread with no project.
        ///
        /// The daemon gives the chat its own new, empty folder under its
        /// managed chats folder and ignores `workspace_path`. A chat cannot
        /// use a worktree.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        chat: bool,
        /// Client-generated id for this start, normally a UUID.
        ///
        /// Makes the start idempotent: a second `create_thread` with the same
        /// id never makes a second thread. While the first is still running
        /// it waits for that outcome; once it has finished it gets the same
        /// answer (`thread_created` for the thread it made, or the same
        /// error). A client resends with the same id after a timeout, a
        /// dropped connection or a reopened draft to learn what happened.
        /// The created thread's summary carries it back as
        /// [`crate::ThreadSummary::start_id`].
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        start_id: Option<String>,
        /// The thread group the new thread starts in (ADR-145, **New thread
        /// in group**). Ignored while this computer's Thread groups switch is
        /// off; an older daemon ignores it too.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        group: Option<crate::ThreadGroup>,
    },
    /// Fork a thread at a settled turn.
    ///
    /// The new thread keeps the source's project, workspace, harness, model and
    /// settings, and starts with the transcript through `turn_id`. The source
    /// is never changed. A turn that is still running or queued is refused with
    /// [`crate::ProtoErrorCode::Conflict`].
    ForkThread {
        /// Thread to copy.
        thread_id: ThreadId,
        /// Last turn the fork keeps, inclusive.
        turn_id: crate::ids::TurnId,
    },
    /// Append a user message to an existing thread.
    SendMessage {
        /// Thread to append to.
        thread_id: ThreadId,
        /// Message text.
        text: String,
        /// Attachments uploaded before this request.
        attachments: Vec<AttachmentId>,
        /// Deliver into the running turn instead of queuing for the next one.
        ///
        /// Refused when the harness has no real mid-turn input. With no turn
        /// running this behaves like an ordinary send.
        #[serde(default)]
        steer: bool,
        /// The running turn this client observed, when it knows one.
        ///
        /// A steer names its target so a turn that ended between the person's
        /// click and the request is refused instead of catching a newer turn.
        /// Omitted (or `None`) means the client last saw an idle thread: while a
        /// turn runs the message waits in the queue.
        #[serde(default)]
        #[ts(optional)]
        turn_id: Option<TurnId>,
        /// Client-generated id for this message, normally a UUID.
        ///
        /// Makes the send idempotent (ADR-093): a second `send_message` with
        /// the same id on the same thread never appends the message twice.
        /// While the first is still running the second waits for its outcome;
        /// once it has finished the second gets the same answer
        /// (`message_accepted`, or the same refusal). The daemon journals the
        /// message under an item id derived from this one, so the answer
        /// survives a daemon restart for as long as the message is in the
        /// thread. A steer is deduplicated the same way, and an unclear steer
        /// stays unclear on a resend rather than being written twice.
        ///
        /// A client resends with the same id after a timeout or a dropped
        /// connection to learn what happened, but only to a daemon whose
        /// `hello` reports `client_message_ids`: an older daemon ignores the
        /// field and would append the message again. Omitted means an
        /// ordinary, non-idempotent send.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        client_message_id: Option<String>,
    },
    /// Change one message waiting in a thread's queue.
    ///
    /// Answered with [`crate::ResponseBody::QueueUpdated`]. A message that is
    /// being promoted to its turn at the same moment is refused instead of
    /// being edited, removed or moved twice.
    QueueMessage {
        /// Thread owning the queue.
        thread_id: ThreadId,
        /// Message to change.
        message_id: crate::ids::QueuedMessageId,
        /// The revision of this message the person saw. A mismatch refuses the action.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional, type = "number")]
        expected_revision: Option<u64>,
        /// What to do with it.
        action: QueueAction,
    },
    /// Read one bounded page of a thread's queue.
    ///
    /// Answered with [`crate::ResponseBody::ThreadQueue`]. The queue is not part
    /// of [`crate::ThreadSummary`] because a full queue can be larger than the
    /// paired transport's frame; a client fetches it separately and pages it
    /// when `total` is larger than the returned page.
    GetThreadQueue {
        /// Thread owning the queue.
        thread_id: ThreadId,
        /// How many messages to skip, for the next page.
        #[serde(default)]
        offset: u32,
    },
    /// Edit an earlier prompt: remove it and everything after it.
    ///
    /// The chosen message and every later item leave the active thread and
    /// the harness's own history. The prompt and its attachments come back in
    /// the answer for the composer. `restore_files` also puts the workspace
    /// back to the checkpoint taken before that message; it is only offered
    /// for a thread in its own worktree (ADR-050).
    RewindThread {
        /// Thread to rewind.
        thread_id: ThreadId,
        /// The sent user message everything is removed from.
        before_item_id: String,
        /// Also restore the workspace to the pre-message snapshot.
        #[serde(default)]
        restore_files: bool,
    },
    /// What rewinding one prompt would really do.
    ///
    /// Answered with [`crate::ResponseBody::RewindPlan`]. The thread summary
    /// only says what the harness can do; this names the method for the
    /// selected prompt, and whether file restore is both available and turned
    /// on for this machine.
    RewindPlan {
        /// Thread the prompt belongs to.
        thread_id: ThreadId,
        /// The sent user message a rewind would remove from.
        before_item_id: String,
    },
    /// This machine's Labs switches for rewinding.
    ///
    /// Answered with [`crate::ResponseBody::RewindSettings`].
    GetRewindSettings,
    /// This machine's Labs switch for git actions (fork pull requests).
    ///
    /// Answered with [`crate::ResponseBody::GitSettings`].
    GetGitSettings,
    /// Turn fork pull requests in the main project on or off for this
    /// machine.
    ///
    /// Answered with the saved [`crate::ResponseBody::GitSettings`].
    SetGitForkPrsEnabled {
        /// New value.
        enabled: bool,
    },
    /// Turn file restore on or off for this machine.
    ///
    /// Answered with the saved [`crate::ResponseBody::RewindSettings`].
    SetRewindSettingsEnabled {
        /// New value.
        enabled: bool,
    },
    /// This machine's Labs switch for compaction checkpoints (ADR-245).
    ///
    /// Answered with [`crate::ResponseBody::CompactionSettings`].
    GetCompactionSettings,
    /// Turn compaction checkpoints on or off for this machine (ADR-245).
    ///
    /// Answered with the saved [`crate::ResponseBody::CompactionSettings`].
    SetCompactionCheckpoints {
        /// New value.
        enabled: bool,
    },
    /// Compact a thread's conversation now (ADR-245).
    ///
    /// A harness that compacts in place gets its own compaction, queued
    /// behind a running turn like a message: Claude Code a `/compact
    /// <focus>` prompt, Codex `thread/compact/start`, OpenCode its compact
    /// endpoint, an ACP agent `/compact` when it advertises one. Any other
    /// harness gets a rein compaction: the next message starts a fresh
    /// session with the checkpoint and recent history, which is refused with
    /// [`crate::ProtoErrorCode::Conflict`] while a turn runs. Answered with
    /// [`crate::ResponseBody::CompactStarted`].
    CompactThread {
        /// Thread to compact.
        thread_id: ThreadId,
        /// What the summary should keep, when the harness takes a focus.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        focus: Option<String>,
    },
    /// Interrupt the running turn.
    Interrupt {
        /// Thread whose turn should stop.
        thread_id: ThreadId,
        /// The running turn the person saw when they pressed Stop (ADR-210).
        /// While another turn runs, the Stop is answered `Ack` and stops
        /// nothing, so a Stop resent after a reconnect never stops the turn
        /// that took its place. A daemon that reports
        /// `hello.idempotent_actions` honours it; an older one ignores it.
        /// Absent: whatever runs now is stopped, as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        turn_id: Option<TurnId>,
    },
    /// Force-stop a thread's agent to free its machine (ADR-140): its running
    /// turn is stopped as `Interrupt` does, and its harness process, with
    /// everything it started, is ended. The next message starts a fresh
    /// session. Answered with `Ack`; an older daemon does not know it (its
    /// `Hello` has no `host_load`).
    ForceStopAgent {
        /// Thread whose agent should stop.
        thread_id: ThreadId,
        /// The agent the person chose: its [`crate::LoadAgent::agent_id`].
        /// When another agent has replaced it on the thread since, nothing is
        /// stopped and the request is refused as a conflict ("that agent
        /// already ended"). Absent from older clients, which stop whichever
        /// agent the thread runs now.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        agent_id: Option<String>,
    },
    /// How much memory and CPU this machine has free, for choosing which
    /// computer a new thread starts on. Answered with
    /// [`crate::ResponseBody::MachineCapacity`] from the daemon's last sample;
    /// asking reads nothing. Sent only to a daemon whose
    /// [`crate::HostLoad::answers_capacity`] is set.
    GetMachineCapacity,
    /// Answer a harness approval request.
    RespondApproval {
        /// Thread raising the hand.
        thread_id: ThreadId,
        /// Opaque approval id from the event stream.
        approval_id: String,
        /// User decision.
        decision: ApprovalDecision,
        /// Selected [`crate::ApprovalOption`] id, when answering a question.
        #[serde(default)]
        option_id: Option<String>,
    },
    /// Change a thread's permission mode.
    ///
    /// Applies to a live session where the harness can switch in place, and
    /// always applies at the next session start. A mode the harness cannot
    /// honour is refused with [`crate::ProtoErrorCode::Unsupported`].
    SetThreadRuntimeMode {
        /// Thread to change.
        thread_id: ThreadId,
        /// New permission autonomy.
        mode: RuntimeMode,
    },
    /// Change a thread's model.
    ///
    /// Applies to a live session where the harness can switch in place, and
    /// always applies at the next session start. The conversation is kept
    /// through the harness's resume path when a session has to restart.
    SetThreadModel {
        /// Thread to change.
        thread_id: ThreadId,
        /// New model slug.
        model: String,
    },
    /// Change a thread's reasoning effort.
    ///
    /// `None` returns the thread to the harness's own default. Only a harness
    /// that exposes a real effort control accepts this; any other refuses with
    /// [`crate::ProtoErrorCode::Unsupported`].
    SetThreadReasoningEffort {
        /// Thread to change.
        thread_id: ThreadId,
        /// New effort value in the harness's vocabulary, or `None` for its
        /// default.
        effort: Option<String>,
    },
    /// Ask for (or stop asking for) a harness's fast tier.
    ///
    /// Only a harness with a real fast tier accepts this; any other refuses
    /// with [`crate::ProtoErrorCode::Unsupported`].
    SetThreadFast {
        /// Thread to change.
        thread_id: ThreadId,
        /// Whether to use the fast tier.
        fast: bool,
    },
    /// Move a thread to another harness between turns.
    ///
    /// The thread keeps its history, workspace and every setting the new
    /// harness offers. The old session is ended, and the first message on the
    /// new harness continues from a bounded handoff of the journaled history.
    /// Any other turn, queued or parked prompt, armed rate-limit resume or
    /// pending approval refuses the switch with [`crate::ProtoErrorCode::Conflict`].
    SwitchThreadHarness {
        /// Thread to switch.
        thread_id: ThreadId,
        /// Harness to run the next turns on.
        harness: HarnessKind,
        /// Configured ACP agent instance when `harness` is
        /// [`HarnessKind::Acp`]; ignored by built-in harnesses.
        #[serde(default)]
        agent_id: Option<String>,
        /// Model slug to start the new harness with.
        model: String,
    },
    /// Legacy (ADR-004): move a thread between the old three tabs.
    ///
    /// A daemon that speaks `thread_lifecycle >= 2` maps it onto ADR-056:
    /// `settled` settles (without the settle preconditions, as the old move
    /// did) and marks the thread visited, `done` un-settles, and `working`
    /// pins (`pinned: true`) or unpins (`pinned: false`).
    SetThreadTab {
        /// Thread to move.
        thread_id: ThreadId,
        /// Destination tab.
        tab: ThreadTab,
        /// Keep an idle thread in Working.
        pinned: bool,
    },
    /// Snooze a thread until `until`; `None` wakes it immediately.
    Snooze {
        /// Thread to snooze.
        thread_id: ThreadId,
        /// Wake time.
        until: Option<DateTime<Utc>>,
        /// Wake it into Active at this place (a drag out of Snoozed); only
        /// with `until: None`. Needs `thread_lifecycle >= 3`.
        #[serde(default)]
        #[ts(optional)]
        placement: Option<ActivePlacement>,
    },
    /// Settle a thread (ADR-056).
    ///
    /// Refused with [`crate::ProtoErrorCode::Conflict`] while a turn runs, an
    /// approval or question waits, or a typed message is queued. Settling
    /// clears the pin, the order keys and the snooze, stops pull-request
    /// watches, turns off limit auto-resume and ends the guest link.
    SettleThread {
        /// Thread to settle.
        thread_id: ThreadId,
    },
    /// Bring a settled thread back to Active (ADR-056).
    UnsettleThread {
        /// Thread to bring back.
        thread_id: ThreadId,
        /// Restore `unsettled_at` to `restore_unsettled_at` (an Undo of a
        /// settle) instead of stamping now.
        #[serde(default)]
        restore: bool,
        /// The value to restore when `restore` is set.
        #[serde(default)]
        #[ts(optional)]
        restore_unsettled_at: Option<DateTime<Utc>>,
        /// Bring it back at this place in Active (a drag out of Settled).
        /// Needs `thread_lifecycle >= 3`.
        #[serde(default)]
        #[ts(optional)]
        placement: Option<ActivePlacement>,
    },
    /// Pin a thread. Pinning a settled thread makes it Active.
    PinThread {
        /// Thread to pin.
        thread_id: ThreadId,
        /// Order inside Pinned (lowercase `a`-`z`, not ending in `a`);
        /// `None` keeps the current key.
        #[serde(default)]
        #[ts(optional)]
        order_key: Option<String>,
        /// Other pinned threads' new keys, written with the pin (a drag into
        /// Pinned). When set, `order_key` also moves a thread that is
        /// already pinned. Needs `thread_lifecycle >= 3`.
        #[serde(default)]
        #[ts(optional)]
        section_keys: Option<Vec<ThreadOrderKey>>,
    },
    /// Remove a thread's pin.
    UnpinThread {
        /// Thread to unpin.
        thread_id: ThreadId,
        /// Put it at this place in Active (a drag out of Pinned). Needs
        /// `thread_lifecycle >= 3`.
        #[serde(default)]
        #[ts(optional)]
        placement: Option<ActivePlacement>,
    },
    /// Move a pinned thread inside Pinned. Refused for an unpinned thread.
    ReorderPinnedThread {
        /// Thread to move.
        thread_id: ThreadId,
        /// New order key.
        order_key: String,
        /// Other pinned threads' new keys, written with the move. Needs
        /// `thread_lifecycle >= 3`.
        #[serde(default)]
        #[ts(optional)]
        section_keys: Option<Vec<ThreadOrderKey>>,
    },
    /// Move a thread inside Active. Refused for a pinned or settled thread.
    ReorderActiveThread {
        /// Thread to move.
        thread_id: ThreadId,
        /// New order key.
        order_key: String,
        /// Other Active threads' new keys, written with the move. Needs
        /// `thread_lifecycle >= 3`.
        #[serde(default)]
        #[ts(optional)]
        section_keys: Option<Vec<ThreadOrderKey>>,
    },
    /// Set one thread's auto-settle behaviour: Follow settings (`true`) or
    /// Never (`false`).
    SetThreadAutoSettle {
        /// Thread to change.
        thread_id: ThreadId,
        /// Follow the machine settings.
        enabled: bool,
    },
    /// Continue a turn a restart of rein cut short (ADR-117): the thread's
    /// `restart_interrupted`. The daemon sends the continuation exactly once,
    /// whoever asks first (this request, a resend of it, or the daemon's own
    /// automatic continuation); a later ask for the same turn is answered as
    /// done. Refused when another turn started since. Needs
    /// `hello.continue_after_restart`.
    ContinueThread {
        /// Thread to continue.
        thread_id: ThreadId,
        /// The cut-short turn, as `restart_interrupted` named it.
        turn_id: TurnId,
    },
    /// Send the interrupted question's answers as a message, or dismiss it.
    AnswerInterruptedQuestion {
        /// Thread to continue.
        thread_id: ThreadId,
        /// The interrupted turn.
        turn_id: TurnId,
        /// Its question.
        approval_id: String,
        /// Picks and text per question, in order. An empty list dismisses.
        answers: Vec<(Vec<String>, String)>,
    },
    /// Set whether one thread continues on its own after a restart
    /// (ADR-117). `false` opts it out; **Continue** still works. Needs
    /// `hello.continue_after_restart`.
    SetThreadContinueAfterRestart {
        /// Thread to change.
        thread_id: ThreadId,
        /// Continue on its own, when the machine's setting allows it.
        enabled: bool,
    },
    /// Put a thread in a group, move it to another group, or take it out
    /// with `None` (ADR-145). The thread takes `group` as given, with this
    /// computer's time as its join time. Refused while this computer's
    /// Thread groups switch is off, and for a subagent or a side chat. Needs
    /// `hello.thread_groups`.
    SetThreadGroup {
        /// Thread to change.
        thread_id: ThreadId,
        /// The group to join, or `None` to leave its group.
        #[serde(default)]
        group: Option<crate::ThreadGroup>,
    },
    /// Rename a thread group on this computer (ADR-145): every thread here
    /// in the group takes `group.name` when that name is newer than the one
    /// it has ([`crate::ThreadGroup::named_after`]), so a late or repeated
    /// rename never undoes a newer one. Answers with how many threads took
    /// it. Needs `hello.thread_groups`.
    RenameThreadGroup {
        /// The group, with its new name and when it was set.
        group: crate::ThreadGroup,
    },
    /// Take every thread on this computer out of a group (ADR-145),
    /// whichever section it is in. Answers with how many left. Needs
    /// `hello.thread_groups`.
    UngroupThreads {
        /// The group to dissolve here.
        group_id: String,
        /// Only threads that joined the group at or before this time leave
        /// it (a join time this computer set). A device that delivers an
        /// ungroup late, after the computer was offline, sends the newest
        /// join time it saw, so a thread that joined since stays. Absent:
        /// every thread here leaves.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        joined_before: Option<DateTime<Utc>>,
        /// Only these threads leave, while they are in this group and joined it
        /// no later than `joined_before`. Needs `hello.ungroup_members`: an
        /// older daemon ignores it and takes out every thread up to the cutoff.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        thread_ids: Option<Vec<ThreadId>>,
    },
    /// Pin or unpin a thread only while it is still in group `group_id`
    /// (ADR-145): a device delivering a Pin group or Unpin group late, after
    /// the computer was offline, never pins a thread that has left the group
    /// since. The group is checked under the thread's lock; a thread in
    /// another group, or in none, is left as it is. Answered like
    /// `PinThread`. Needs `hello.thread_groups`.
    PinGroupMember {
        /// Thread to pin or unpin.
        thread_id: ThreadId,
        /// The group the thread must still be in.
        group_id: String,
        /// `true` to pin, `false` to unpin.
        pinned: bool,
    },
    /// Turn this machine's Thread groups switch on or off (ADR-145), leaving
    /// every other lifecycle setting as stored. Answered with the saved
    /// [`crate::ResponseBody::ThreadLifecycleSettings`]. Needs
    /// `hello.thread_groups`.
    SetThreadGroupsEnabled {
        /// New value.
        enabled: bool,
    },
    /// Record that the person opened a thread; this clears `unread`.
    VisitThread {
        /// Thread that was opened.
        thread_id: ThreadId,
    },
    /// Archive a thread (ADR-274): it keeps its whole history and leaves
    /// every list until it is restored, or until a message, a pin or a
    /// question brings it back.
    ///
    /// Refused when `SettleThread` would be, and for a subagent or a side
    /// chat, which lists under its thread. A thread that is not settled
    /// settles with it. Needs `thread_lifecycle >= 6`.
    ArchiveThread {
        /// Thread to archive.
        thread_id: ThreadId,
    },
    /// Restore an archived thread: to Settled if it was settled when it was
    /// archived, and to Active otherwise. Changes nothing on a thread that is
    /// not archived. Needs `thread_lifecycle >= 6`.
    UnarchiveThread {
        /// Thread to restore.
        thread_id: ThreadId,
    },
    /// Mark a thread's last finished turn as not seen yet, which sets
    /// `unread` until the next `VisitThread`. Refused when no turn has
    /// finished. Needs `thread_lifecycle >= 6`.
    MarkThreadUnread {
        /// Thread to mark.
        thread_id: ThreadId,
    },
    /// Read this machine's auto-settle settings.
    GetThreadLifecycleSettings,
    /// Change this machine's auto-settle settings.
    SetThreadLifecycleSettings {
        /// New settings.
        settings: crate::ThreadLifecycleSettings,
    },
    /// How much space this machine's thread history takes and how much of it
    /// is free (ADR-263). Needs `hello.journal_space`.
    GetJournalSpace,
    /// Give the free space of this machine's thread history back to the disk
    /// (ADR-263).
    ///
    /// The file is rebuilt in the background and no message can be recorded
    /// meanwhile, so it is refused while an agent works and when the disk has
    /// no room for the copy. Answered at once with
    /// [`crate::ResponseBody::JournalSpace`]; ask `GetJournalSpace` for the
    /// outcome. Needs `hello.journal_space`.
    ReclaimJournalSpace,
    /// Subscribe to event topics after `Hello`.
    Subscribe {
        /// Send this computer's current damaged thread count and changes to it on the threads topic.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        watch_damaged_threads: Option<bool>,
        /// The daemon_boot_id that issued since_seq. A replaced history requires a fresh snapshot.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        since_boot_id: Option<String>,
        /// Topics to subscribe to.
        topics: Vec<Topic>,
        /// Replay daemon-global events after this sequence before going live.
        ///
        /// `None` starts at the live edge. The daemon fixes the journal head
        /// under its append lock, then streams the replay without holding it
        /// and holds this connection's live events until the replay is sent,
        /// so the replay is a gap-free prefix of the stream that follows.
        #[serde(default)]
        #[ts(type = "number | null")]
        since_seq: Option<u64>,
        /// The client can reload instead of replaying (ADR-094).
        ///
        /// When the gap after `since_seq` is longer than the daemon replays,
        /// it sends no history and answers `Subscribed` with
        /// `snapshot_required`. A client that omits this (an older one) gets
        /// the whole gap replayed, as before.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[ts(as = "Option<bool>", optional)]
        accepts_snapshot: bool,
        /// The threads whose transcript this connection follows, as
        /// [`Self::WatchThreads`] names them, applied before the replay
        /// (ADR-114).
        ///
        /// The replay and the `snapshot_required` count then leave out the
        /// transcript detail of every other thread, exactly as the live
        /// stream does afterwards, so a client waking from sleep is not sent
        /// (or told to reload over) another thread's tokens. `None` keeps the
        /// set the connection already has: every thread on a new one. Only a
        /// daemon whose `hello` reports `thread_watch` reads it; a client
        /// sends it only then.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        thread_ids: Option<Vec<ThreadId>>,
    },
    /// Names the threads whose transcript this connection follows (ADR-114).
    ///
    /// Until it is sent a connection receives every thread's events, as
    /// before. Once it is, the daemon leaves out the transcript detail of
    /// every other thread: `message_delta`, `tool_call`, `item_completed` and
    /// `plan`. Summaries and every other event still arrive for all threads,
    /// so lists, alerts and subagent panels are unchanged. The cursor moves
    /// past what was left out through [`crate::ServerFrame::Watermark`]. Each
    /// call replaces the set; a thread added later is read with
    /// [`Self::GetThread`]. Only a daemon whose `hello` reports `thread_watch`
    /// understands it.
    WatchThreads {
        /// Threads to follow in full.
        thread_ids: Vec<ThreadId>,
    },
    /// Start a chunked attachment upload (ADR-008).
    ///
    /// The daemon answers with a [`crate::UploadTicket`]; bytes follow as
    /// binary `blob_chunk` frames on its stream id, and
    /// [`Self::CommitUpload`] makes the blob addressable.
    BeginUpload {
        /// Original file name; the daemon sanitizes it before storing.
        name: String,
        /// Declared size in bytes; the daemon rejects a larger blob.
        #[ts(type = "number")]
        size: u64,
        /// Client's best guess at the media type; the daemon sniffs the bytes.
        #[serde(default)]
        mime_hint: Option<String>,
    },
    /// Verify and finish an upload.
    ///
    /// `blake3` is the 64-character lowercase hex BLAKE3 digest of the whole
    /// file. A mismatch keeps the upload open so the client can resume or
    /// abort; a matching digest returns the content address and dedupes
    /// against an existing blob.
    CommitUpload {
        /// Upload opened by [`Self::BeginUpload`].
        upload_id: String,
        /// Declared BLAKE3 digest.
        blake3: String,
    },
    /// Discard an upload and its partial bytes.
    AbortUpload {
        /// Upload opened by [`Self::BeginUpload`].
        upload_id: String,
    },
    /// Ask how many bytes an upload has accepted, so it can resume.
    QueryUpload {
        /// Upload opened by [`Self::BeginUpload`].
        upload_id: String,
    },
    /// Stream a committed blob back as binary `blob_chunk` frames.
    GetBlob {
        /// Content address from a [`crate::Attachment`].
        id: AttachmentId,
        /// Byte range to read; `None` reads the whole blob.
        #[serde(default)]
        range: Option<BlobRange>,
        /// Read the generated 256 px thumbnail instead of the original.
        #[serde(default)]
        thumbnail: bool,
    },
    /// Copy an image an agent showed in a thread into the blob store.
    ///
    /// `path` is the destination of a Markdown image or file link exactly as
    /// the client parsed it from an assistant message (`/tmp/shot.png`,
    /// `C:\Users\a\shot.png`, `file:///…`, or workspace-relative). The
    /// daemon refuses a path that no assistant message of `thread_id` names,
    /// and anything that is not a regular image file under its size cap
    /// (ADR-128). The answer names a blob to fetch with [`Self::GetBlob`], so
    /// the bytes travel the same way an attachment's do.
    ResolveMessageImage {
        /// Thread whose assistant messages must name the path.
        thread_id: ThreadId,
        /// The Markdown destination as written.
        path: String,
    },
    // ------------------------------------------------------------------
    // Terminal, filesystem, MCP, skills, proxy, usage and forge requests.
    // ------------------------------------------------------------------
    /// Open a PTY on `host` in `cwd`, optionally from a thread.
    ///
    /// `shell` defaults to the daemon user's `$SHELL` (or `%ComSpec%` /
    /// `pwsh` on Windows), which is the entry `TerminalShells` marks as
    /// default; `args` are passed to it verbatim.
    TerminalOpen {
        /// Owning thread, when opened from one.
        #[serde(default)]
        thread_id: Option<ThreadId>,
        /// Host that runs the PTY.
        host: HostId,
        /// Absolute working directory.
        cwd: String,
        /// Executable to spawn; `None` uses the host default shell.
        #[serde(default)]
        shell: Option<String>,
        /// Extra arguments for the shell executable.
        #[serde(default)]
        args: Vec<String>,
        /// Initial columns.
        cols: u16,
        /// Initial rows.
        rows: u16,
    },
    /// Attach a viewer, returning a snapshot and the sequence it replaces.
    TerminalAttach {
        /// Terminal to attach.
        terminal_id: TerminalId,
        /// Viewer width, when known; participates in smallest-viewer sizing.
        #[serde(default)]
        cols: Option<u16>,
        /// Viewer height, when known.
        #[serde(default)]
        rows: Option<u16>,
        /// Whether this client names the output position on every marked reply
        /// with protocol 2 numbering: the chunk where the query **starts**.
        ///
        /// The field is new rather than reused because the first version of
        /// positioned replies numbered answers by the chunk where the query
        /// *ended*. An older client sends no such field (or only
        /// `reply_positions`), so it is treated as legacy and its answers are
        /// never correlated with a position; an older daemon ignores the field
        /// and applies its own single-owner rule. While one such viewer is
        /// attached the terminal keeps that legacy rule.
        #[serde(default)]
        reply_positions_v2: bool,
        /// Accept binary snapshot parts for large attaches and resyncs (ADR-192).
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        snapshot_parts: Option<bool>,
    },
    /// List the shells installed on `host`, default first.
    TerminalShells {
        /// Host to inspect; must be this daemon's host.
        host: HostId,
    },
    /// List terminals owned by this daemon.
    TerminalList {
        /// Filter to one thread, or every terminal when `None`.
        #[serde(default)]
        thread_id: Option<ThreadId>,
    },
    /// Resize one viewer's viewport. The effective size is the smallest viewer.
    TerminalResize {
        /// Terminal to resize.
        terminal_id: TerminalId,
        /// New columns for this viewer.
        cols: u16,
        /// New rows for this viewer.
        rows: u16,
    },
    /// Acknowledge output through `up_to_chunk`, opening credit for more.
    TerminalAck {
        /// Terminal whose output is acknowledged.
        terminal_id: TerminalId,
        /// Highest contiguous chunk sequence the client applied.
        #[ts(type = "number")]
        up_to_chunk: u64,
    },
    /// Close a terminal and kill its process group.
    TerminalClose {
        /// Terminal to close.
        terminal_id: TerminalId,
    },
    /// Stop viewing a terminal and leave it running: this connection's viewer
    /// goes, so the terminal can be closed once nobody views it, and its size
    /// no longer counts. For a terminal the client did not open itself (a
    /// project action's, ADR-147). A daemon without it answers with an error
    /// the client can ignore; the viewer then goes when the socket closes.
    TerminalDetach {
        /// Terminal to stop viewing.
        terminal_id: TerminalId,
    },
    /// List one directory lazily, respecting `.gitignore`.
    ///
    /// `workspace` is a canonical workspace root the daemon has authorised;
    /// `path` is relative to it and may be empty for the root.
    FsList {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Workspace-relative directory path.
        path: String,
        /// Request later badges for this listing with hello.workspace_updates.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        listing_id: Option<String>,
    },
    /// Read one file as text, with encoding detection and an etag.
    FsRead {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Workspace-relative file path.
        path: String,
        /// Also return the raw bytes as standard base64.
        ///
        /// The HTML preview uses this to inline relative images, fonts and
        /// other binary assets as `data:` URLs. Text reads leave it unset.
        #[serde(default)]
        bytes_base64: bool,
        /// Refuse a text read larger than this many bytes.
        ///
        /// The preview asks for a preview-sized cap so one decoded document or
        /// stylesheet fits a secure-transport frame. A larger file is not an
        /// error: it comes back with `content_omitted` and its size. Raw-byte
        /// reads keep their own frame-sized cap.
        #[serde(default)]
        #[ts(optional, type = "number")]
        max_bytes: Option<u64>,
    },
    /// Find files by name, best match first (ADR-256).
    ///
    /// Sent only to a daemon whose hello reports `fs_find_files`. The daemon
    /// looks at every file the repository does not ignore, however deep.
    FsFindFiles {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Part of a path; its characters may be spread over it, in order.
        /// Empty lists the shortest paths.
        query: String,
        /// Result cap; the daemon clamps it.
        limit: u32,
        /// Accept partial or previous results during a scan with search_details.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        progressive: Option<bool>,
    },
    /// Stream one file's bytes as binary `blob_chunk` frames (ADR-256).
    ///
    /// Sent only to a daemon whose hello reports `fs_download`. Unlike
    /// [`Self::FsRead`], the file does not have to fit one frame; the daemon
    /// refuses one past its own cap.
    FsDownload {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Workspace-relative file path.
        path: String,
    },
    /// Write one file, refusing to overwrite a version the client did not see.
    FsWrite {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Workspace-relative file path.
        path: String,
        /// Full replacement content.
        content: String,
        /// Etag the edit was based on; `None` writes only when the file is new.
        base_etag: Option<String>,
        /// The selected turn for a checkpoint-backed Revert (ADR-222).
        /// Send only with hello.guarded_revert.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        revert: Option<crate::DiffAgainst>,
    },
    /// Create an empty file or a directory.
    FsCreate {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Workspace-relative path to create.
        path: String,
        /// File or directory.
        kind: crate::fs::FsCreateKind,
    },
    /// Rename or move a path inside the workspace.
    FsRename {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Current workspace-relative path.
        from: String,
        /// New workspace-relative path.
        to: String,
    },
    /// Move a path into the daemon's trash directory.
    FsDelete {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Workspace-relative path.
        path: String,
        /// Etag of the file the person saw. When set, the daemon refuses with
        /// `conflict` unless the path is still a file with exactly these
        /// bytes, so a revert never trashes edits made after the review was
        /// shown. An older daemon ignores it and deletes unconditionally.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        base_etag: Option<String>,
        /// The selected turn for a checkpoint-backed Revert (ADR-222).
        /// Send only with hello.guarded_revert.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        revert: Option<crate::DiffAgainst>,
    },
    /// Restore a previously deleted path from the trash directory.
    FsRestore {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Trash id returned by `FsDelete`.
        trash_id: String,
    },
    /// Search the workspace, streaming results as `fs_search_batch` events.
    FsSearch {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Text or regular expression to find.
        query: String,
        /// Treat `query` as a regular expression.
        regex: bool,
        /// Match case exactly.
        case_sensitive: bool,
        /// Optional glob filter such as `*.ts` or `src/**`.
        glob: Option<String>,
        /// Result cap; the daemon clamps it.
        max_results: Option<u32>,
    },
    /// Subscribe this connection to filesystem changes in one workspace.
    ///
    /// An empty `paths` list watches the whole tree. Changes arrive as
    /// transient `fs_changed` events, or with `batch` as `fs_changed_batch`
    /// events (ADR-209).
    FsWatch {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Workspace-relative files or directories to report.
        paths: Vec<String>,
        /// Gather changes into `fs_changed_batch` events: about 100 ms of
        /// changes per event, one entry per path, and a `rescan` flag when
        /// some were lost. An older daemon ignores it and sends one
        /// `fs_changed` per change.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        batch: bool,
    },
    /// Stop a search started by `FsSearch` on this connection (ADR-209).
    ///
    /// Sent only to a daemon whose hello reports `fs_search_cancel`. An
    /// unknown or finished search is not an error.
    FsSearchCancel {
        /// The id `FsSearchStarted` returned.
        search_id: String,
    },
    /// Stop sending filesystem changes for this connection.
    FsUnwatch {
        /// Canonical workspace root.
        workspace: String,
    },
    /// Compare one file against `HEAD` or one agent turn's pre-turn snapshot.
    FsDiff {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Workspace-relative file path.
        path: String,
        /// Which scope to compare against.
        against: crate::fs::DiffAgainst,
    },
    /// List the files one agent turn touched, with line counts.
    FsTurnChanges {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Thread that owns the turn.
        thread_id: ThreadId,
        /// Turn whose pre-turn snapshots are the base.
        turn_id: crate::ids::TurnId,
    },
    /// List the files a branch or commit range changed.
    FsDiffFiles {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Scope to list; only `base` and `commit` are valid here.
        against: crate::fs::DiffAgainst,
    },
    /// List the newest commits in the branch comparison.
    FsDiffCommits {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Branch to compare against, or `None` for the repository default.
        base: Option<String>,
    },
    /// List the branch names a diff can be compared against.
    FsBranches {
        /// Host that owns the filesystem.
        host: HostId,
        /// Canonical workspace root.
        workspace: String,
        /// Case-insensitive substring for a branch page with search_details.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        query: Option<String>,
        /// Maximum names on a page, clamped to 1 through 200.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        limit: Option<u32>,
        /// Continuation for the same workspace, ref snapshot and query.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        cursor: Option<String>,
    },
    /// List every MCP server known to this daemon (phase 4).
    ///
    /// Kept as a distinct variant because it predates the general
    /// [`ClientRequest::Mcp`] envelope; it is equivalent to
    /// `Mcp { request: McpRequest::ListServers }`.
    McpList,
    /// Add or update an MCP server.
    McpUpsert {
        /// Full configuration, including any new secret values.
        input: crate::mcp::McpServerInput,
    },
    /// Remove an MCP server and its secrets.
    McpRemove {
        /// Server name.
        name: String,
    },
    /// One MCP hub operation (ADR-006).
    ///
    /// Every new operation rides this envelope so the MCP surface can grow
    /// without adding top-level request variants (and TypeScript
    /// discriminants) for each one.
    Mcp {
        /// Operation to perform.
        request: crate::mcp::McpRequest,
    },
    /// One memory operation (ADR-085).
    ///
    /// Memory grows over five phases, so its requests ride one envelope like
    /// [`Self::Mcp`] instead of adding top-level variants for each.
    Memory {
        /// Operation to perform.
        request: crate::memory::MemoryRequest,
    },
    /// One instructions operation (ADR-242): the person's own instruction
    /// layers and what each harness receives. Answered while memory is off
    /// too; a daemon that predates them does not set `instructions` in its
    /// handshake.
    Instructions {
        /// Operation to perform.
        request: crate::instructions::InstructionsRequest,
    },
    /// One vault sync operation (ADR-249): Settings → Sync, the trust
    /// question and a layer's conflicted draft. A daemon that predates vault
    /// sync answers it with an error, and the app says so.
    Vault {
        /// Operation to perform.
        request: crate::vault_status::VaultRequest,
    },
    /// One workflow operation (ADR-152).
    ///
    /// Like [`Self::Memory`], workflows ride one envelope instead of a
    /// top-level variant per operation. A daemon that predates workflows does
    /// not set `workflows` in its handshake, and a client asks it nothing.
    Workflow {
        /// Operation to perform.
        request: crate::workflows::WorkflowRequest,
    },
    /// List skills, the install matrix and per-harness directories.
    SkillsList {
        /// Host to inspect.
        host: HostId,
    },
    /// Add a skill from a local folder, a pinned git commit or a harness
    /// directory, then install it into the selected harnesses.
    SkillsAdd {
        /// Host that owns the registry and the harness directories.
        host: HostId,
        /// Where to read the skill from.
        source: crate::skills::SkillSource,
        /// Harnesses to install into; empty adds to the registry only.
        #[serde(default)]
        harnesses: Vec<HarnessKind>,
        /// Override the frontmatter name.
        #[serde(default)]
        name: Option<String>,
    },
    /// Replace the current version from a source and reinstall managed copies.
    SkillsUpdate {
        /// Host that owns the registry.
        host: HostId,
        /// Skill to update.
        skill_id: String,
        /// Where to read the new version from.
        source: crate::skills::SkillSource,
    },
    /// Remove a skill and every rein-managed installed copy.
    SkillsRemove {
        /// Host that owns the registry.
        host: HostId,
        /// Skill to remove.
        skill_id: String,
    },
    /// Enable or disable a skill for one harness on this machine.
    SkillsSetEnabled {
        /// Host that owns the skill.
        host: HostId,
        /// Skill id.
        skill_id: String,
        /// Harness to toggle. Enabling installs the managed copy when missing.
        harness: HarnessKind,
        /// Whether the skill is enabled.
        enabled: bool,
    },
    /// Scan the harness directories and preview what an import would change.
    SkillsImportPreview {
        /// Host to scan.
        host: HostId,
    },
    /// Import the selected candidates from the last preview.
    SkillsImportCommit {
        /// Host that owns the registry.
        host: HostId,
        /// Candidate ids from [`ResponseBody::SkillsImportPreview`].
        candidate_ids: Vec<String>,
        /// Also take over each selected harness folder whose content matches
        /// the registry: rein writes its marker there (no skill file changes)
        /// and records the install, so later versions from sync replace it.
        #[serde(default)]
        manage: bool,
    },
    /// List unresolved skill conflicts with the ids `SkillsResolveConflict`
    /// expects.
    SkillsConflicts {
        /// Host that owns the registry.
        host: HostId,
    },
    /// Resolve one content conflict surfaced by an import or a sync.
    SkillsResolveConflict {
        /// Host that owns the registry.
        host: HostId,
        /// Conflict id.
        conflict_id: String,
        /// How to settle it.
        resolution: crate::skills::SkillConflictResolution,
    },
    /// Push local changes to connect and apply remote changes.
    SkillsSyncNow,
    /// List the skill folders rein does not manage, for the managed-mode
    /// review (ADR-076). Reads only.
    SkillsManagedPreview {
        /// Host whose harness directories to scan.
        host: HostId,
    },
    /// Turn managed mode on or off (ADR-076).
    ///
    /// On: each reviewed folder gets its choice, and any folder without a
    /// valid choice (including one that changed since the review, whose id
    /// no longer matches) is set aside. The mode is recorded only after every
    /// folder is handled. Off: set-aside folders go back where they were.
    SkillsSetManaged {
        /// Host that owns the harness directories.
        host: HostId,
        /// The new mode.
        enabled: bool,
        /// Per-folder choices from [`ResponseBody::SkillsManagedPreview`].
        #[serde(default)]
        choices: Vec<crate::skills::SkillManagedChoice>,
    },
    /// Turn the Labs switch for managed skills on or off for this machine.
    /// Off also turns managed mode off, putting set-aside folders back.
    /// Answered with the new [`ResponseBody::Skills`] inventory.
    SkillsSetManagedLabs {
        /// Host that owns the harness directories.
        host: HostId,
        /// Whether the Labs switch is on.
        enabled: bool,
    },
    /// Restore, import or delete one skill rein moved aside.
    SkillsDisabledAction {
        /// Host that owns the harness directories.
        host: HostId,
        /// [`crate::skills::SkillDisabledEntry::id`].
        entry_id: String,
        /// What to do.
        action: crate::skills::SkillDisabledAction,
    },
    /// Turn one skill on or off on this machine (ADR-130). On: every
    /// detected harness sees it exactly once; off: none does.
    /// Answered with [`ResponseBody::SkillAdded`].
    SkillsSetOn {
        /// Host that owns the skill.
        host: HostId,
        /// Skill id.
        skill_id: String,
        /// The new state.
        on: bool,
    },
    /// Keep one folder of a duplicated skill and set the others aside
    /// (ADR-130). Answered with the new [`ResponseBody::Skills`] inventory.
    SkillsResolveDuplicate {
        /// Host that owns the folders.
        host: HostId,
        /// The duplicated skill name.
        name: String,
        /// [`crate::skills::SkillPlace::path`] of the folder to keep.
        keep_path: String,
    },
    /// List the skills a skills.sh package offers, without installing.
    SkillsListPackage {
        /// Host that runs the `skills` CLI.
        host: HostId,
        /// `owner/repo` or a GitHub URL.
        package: String,
    },
    /// Install skills from a skills.sh package with the `skills` CLI (or
    /// rein's git download without Node.js) and bring them into rein.
    SkillsAddPackage {
        /// Host that runs the `skills` CLI.
        host: HostId,
        /// `owner/repo` or a GitHub URL.
        package: String,
        /// Skill names to install; empty installs the package's only skill.
        #[serde(default)]
        skills: Vec<String>,
    },
    /// Compare two versions of one skill.
    SkillsDiff {
        /// Host that owns the registry.
        host: HostId,
        /// Skill to compare.
        skill_id: String,
        /// Older version; `None` compares the current version against empty.
        #[serde(default)]
        from_version: Option<String>,
        /// Newer version; `None` uses the current version.
        #[serde(default)]
        to_version: Option<String>,
    },
    // ------------------------------------------------------------------
    // Phase 5: CLIProxyAPI profiles (ADR-015).
    // ------------------------------------------------------------------
    /// List stored CLIProxyAPI profiles, without secrets.
    ListProxyProfiles,
    /// Add one profile and store its keys in the daemon secret store.
    AddProxyProfile {
        /// Profile fields and secrets.
        profile: crate::proxy::ProxyProfileDraft,
    },
    /// Update one profile. `None` fields are left unchanged.
    UpdateProxyProfile {
        /// Profile to update.
        profile_id: crate::proxy::ProxyProfileId,
        /// Field-wise patch.
        patch: crate::proxy::ProxyProfilePatch,
    },
    /// Remove one profile and its stored secrets.
    RemoveProxyProfile {
        /// Profile to remove.
        profile_id: crate::proxy::ProxyProfileId,
    },
    /// Probe one profile and return its capabilities and diagnostics.
    TestProxyProfile {
        /// Profile to probe.
        profile_id: crate::proxy::ProxyProfileId,
    },
    /// List the models one profile can serve, with provenance.
    ///
    /// Answers from the daemon's cached catalogue when one exists; `refresh`
    /// re-reads it from the proxy.
    ListProxyModels {
        /// Profile to read.
        profile_id: crate::proxy::ProxyProfileId,
        /// Re-read the catalogue from the proxy instead of the cache.
        #[serde(default)]
        refresh: bool,
        /// The access key whose catalogue to read, by id; `None` (and an
        /// older client) reads the profile's first key.
        #[serde(default)]
        #[ts(optional)]
        access_key: Option<String>,
    },
    /// Enable or disable routing one harness through one profile, and
    /// optionally choose the access key it uses.
    ///
    /// To change only the key, send the toggle's current `enabled` with the
    /// new `access_key`.
    SetProxyHarnessOverride {
        /// Profile whose toggle changes.
        profile_id: crate::proxy::ProxyProfileId,
        /// Harness affected.
        harness: HarnessKind,
        /// New state.
        enabled: bool,
        /// The access key the harness should use, by id. `None` (and an
        /// older client) leaves the choice as it is; an unknown id is
        /// rejected.
        #[serde(default)]
        #[ts(optional)]
        access_key: Option<String>,
    },
    /// Make the saved harness overrides take effect now.
    ///
    /// Sessions already running keep the routing they started with, so the
    /// daemon interrupts any live turn of a routed harness and drops its
    /// session. The next message starts a fresh one with the new routing.
    ApplyProxyOverrides {
        /// Profile whose overrides were changed.
        profile_id: crate::proxy::ProxyProfileId,
    },
    /// Read credential health and cooldowns for one profile.
    ListProxyLimits {
        /// Profile to read.
        profile_id: crate::proxy::ProxyProfileId,
    },
    /// Pick a model (and account) to retry on after a limit.
    PickProxyFailover {
        /// Profile that will serve the retry.
        profile_id: crate::proxy::ProxyProfileId,
        /// Model that just hit its limit.
        current_model: String,
        /// Selection policy.
        policy: crate::proxy::ProxyFailoverPolicy,
        /// The access key whose catalogue the candidates come from, by id:
        /// the key of the harness being failed over. `None` (and an older
        /// client) uses the profile's first key; an unknown id is rejected.
        #[serde(default)]
        #[ts(optional)]
        access_key: Option<String>,
    },
    /// Legacy usage query, kept for wire compatibility.
    ///
    /// Superseded by [`Self::GetUsage`]; kept so the wire contract does not
    /// rename a variant an older client may already know.
    UsageQuery {
        /// Optional lower bound.
        since: Option<DateTime<Utc>>,
        /// Optional host filter.
        host: Option<HostId>,
    },
    // ------------------------------------------------------------------
    // Phase 5: metering, limits and auto-resume (ADR-024).
    // ------------------------------------------------------------------
    /// Query the durable usage ledger.
    GetUsage {
        /// What to aggregate over.
        scope: crate::usage::UsageScope,
        /// Thread id or workspace path, required for those scopes.
        scope_id: Option<String>,
        /// Half-open time range.
        range: crate::usage::UsageRange,
        /// Breakdown to produce.
        group_by: crate::usage::UsageGroupBy,
        /// Optional hour/day series.
        bucket: Option<crate::usage::UsageBucket>,
        /// Optional grouping for the stacked series, when `bucket` is set.
        #[serde(default)]
        series_group_by: Option<crate::usage::UsageGroupBy>,
        /// Include subagent children in a thread-scoped report.
        ///
        /// With this set, `scope_id` names a parent thread and the report adds
        /// every child's turns; without it only the thread's own rows count.
        #[serde(default)]
        include_children: bool,
        /// Count a model merged with others (`SetUsageModelMerges`) in its
        /// merged row, for model groups and series. Only the Usage page asks;
        /// every other report keeps exact model ids. An older daemon ignores
        /// it and reports exact ids.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        merge_models: bool,
    },
    /// Devices that paired through a typed code and still await a human
    /// comparing the short authentication string with the new device's screen.
    PairingConfirmations,
    /// Record the host's decision on a pending pairing.
    ///
    /// Confirming admits the device key on the transport; rejecting removes and
    /// revokes it. Only a device holding `admin` may decide.
    ConfirmPairing {
        /// Connect device id from [`Self::PairingConfirmations`].
        device_id: DeviceId,
        /// `true` admits the device, `false` revokes it.
        confirm: bool,
        /// The confirmation that was on screen. The decision is refused with
        /// `conflict` once the device is pending with another key.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        confirmation_id: Option<String>,
    },
    /// Read the daemon's network-access setting and its dial addresses.
    ///
    /// Addresses are what another device on the same LAN or tailnet dials,
    /// for example `192.168.1.20:47810`; they are empty while the listener is
    /// off or failed to bind.
    GetNetworkAccess,
    /// Read the daemon's own link to rein-connect: whether it is up and since
    /// when, when the next attempt is due and why the last one failed.
    ///
    /// A daemon older than this request answers it as unknown; a client then
    /// shows nothing rather than a guess.
    GetRelayStatus,
    /// Sign this computer in to rein-connect for the desktop app (ADR-096).
    ///
    /// The daemon starts a device grant as a `daemon` device and polls it in
    /// the background; the desktop's own session approves it through
    /// `POST /v1/auth/device/approve`. The session is saved exactly as
    /// `reind login` saves it, and the relay link picks it up. One sign-in at
    /// a time: a new start replaces the one in progress.
    ///
    /// Only the local loopback socket may send this; a paired device is
    /// refused whatever its scopes. A daemon older than this request answers
    /// it as unknown, and the client falls back to the `reind login` hint.
    StartConnectSignIn {
        /// rein-connect base URL.
        connect_url: String,
        /// OIDC provider id on that rein-connect.
        provider: String,
        /// Machine name to register; the CLI's default (the host name) when
        /// absent.
        #[serde(default)]
        #[ts(optional)]
        machine_name: Option<String>,
        /// The account the desktop is signed in to. A computer signed in to
        /// another account on the same rein-connect is then reported, not
        /// treated as already signed in.
        #[serde(default)]
        #[ts(optional)]
        expected_user_id: Option<String>,
        /// Sign in even when this computer holds another session; the new
        /// session replaces it once approved.
        #[serde(default)]
        replace: bool,
    },
    /// Stop a sign-in started with `StartConnectSignIn`. Nothing happens when
    /// none is in progress.
    CancelConnectSignIn,
    /// Turn the dedicated network listener on or off.
    ///
    /// Enabling binds `<wildcard>:<network port>` (default `47810`) and serves
    /// only `/healthz` and the Noise routes `/secure` and `/secure-mcp`;
    /// plaintext `/ws` stays loopback-only. The setting is persisted in the
    /// daemon data directory and applies without a restart.
    SetNetworkAccess {
        /// Whether the listener should be running.
        enabled: bool,
    },
    /// Open a one-time direct (LAN/tailnet) pairing QR.
    ///
    /// Needs network access on and at least one non-loopback address. A new
    /// offer replaces any pairing that is already open, so the CLI and the UI
    /// never arm two secrets at once.
    CreateDirectPairing {
        /// Scopes the new device is granted; every scope when empty. The
        /// caller must hold each of them.
        #[serde(default)]
        scopes: Vec<crate::connect::PairScope>,
        /// Label shown next to the QR; the host name when absent.
        #[serde(default)]
        label: Option<String>,
    },
    /// Close the open direct pairing and disarm its one-time secret.
    CancelDirectPairing,
    /// List devices paired directly with this computer (LAN/tailnet QR or
    /// `reind pair --direct`). Devices paired through connect are not here.
    ListDirectDevices,
    /// Remove a directly paired device and drop its live sessions.
    RevokeDirectDevice {
        /// The device's Noise static key, hex, from [`Self::ListDirectDevices`].
        key: String,
    },
    /// Read known usage limits and the auto-resume policy.
    GetLimits,
    /// Read how much is left on every account this host's harnesses use:
    /// the local CLIs' own accounts and each CLIProxyAPI profile's
    /// credentials.
    ///
    /// Answers from a short cache; `refresh` reads again, at most once every
    /// few seconds per source.
    GetAccountLimits {
        /// Read the sources again instead of answering from the cache.
        #[serde(default)]
        refresh: bool,
    },
    /// This machine's account-limit settings (the background read interval).
    ///
    /// Answered with [`crate::ResponseBody::AccountLimitsSettings`].
    GetAccountLimitsSettings,
    /// Save this machine's account-limit settings.
    ///
    /// Answered with the saved [`crate::ResponseBody::AccountLimitsSettings`].
    SetAccountLimitsSettings {
        /// The new settings.
        settings: crate::usage::AccountLimitsSettings,
    },
    /// This machine's custom model prices.
    ///
    /// Answered with [`crate::ResponseBody::UsagePrices`]. Only a daemon that
    /// reports `hello.usage_prices` understands it.
    GetUsagePrices,
    /// Set or clear custom model prices. `None` returns a model to the
    /// built-in price; models not named keep theirs.
    ///
    /// Answered with the saved [`crate::ResponseBody::UsagePrices`].
    SetUsagePrices {
        /// Model id to its new price, or `None` to remove it.
        changes: std::collections::BTreeMap<String, Option<crate::usage::ModelPriceOverride>>,
    },
    /// Hide models from the Usage page's model lists, or show them again.
    /// Hiding only declutters the view: a hidden model's turns still count in
    /// every total. Models not named keep their setting.
    ///
    /// Answered with the saved [`crate::ResponseBody::UsagePrices`]. Only a
    /// daemon that reports `hello.usage_hidden_models` understands it.
    SetHiddenUsageModels {
        /// Model id to `true` to hide it or `false` to show it again.
        changes: std::collections::BTreeMap<String, bool>,
        /// Undoing a hide: the `mark` its answer gave. Every model named must
        /// be shown (`false`) and still be hidden by that hide; when one was
        /// shown or hidden again since (by any device), nothing is saved and
        /// the answer is a conflict. An older daemon ignores it.
        #[serde(default)]
        #[ts(optional, as = "Option<String>")]
        hidden_by: Option<String>,
        /// The merged rows this change was chosen from, as for
        /// `SetUsageModelMerges`: each row's name to the members the sender
        /// saw in it. When one holds other members now, or a named model is
        /// in a row not listed, nothing is saved and the answer is a
        /// conflict. The Usage page sends it when it hides a merged row.
        #[serde(default)]
        #[ts(
            optional,
            as = "Option<std::collections::BTreeMap<String, Vec<String>>>"
        )]
        seen_rows: Option<std::collections::BTreeMap<String, Vec<String>>>,
    },
    /// Merge models into one row of the Usage page's "By model" list, or take
    /// them out again. Merging is only a view: totals and custom prices stay
    /// per exact model id. Models not named keep their setting; a row left
    /// with fewer than two models is dissolved. Renaming a row sets every
    /// member to the new name.
    ///
    /// Answered with [`crate::ResponseBody::UsageModelMerges`]: the saved
    /// settings and exactly what changed, so the change can be undone. Only a
    /// daemon that reports `hello.usage_model_merges` understands it.
    SetUsageModelMerges {
        /// Model id to the name of the row it joins, or `None` to take it out.
        changes: std::collections::BTreeMap<String, Option<String>>,
        /// The rows this change was built from: each row's name to the
        /// members the sender saw in it (empty: no such row). With it the
        /// daemon saves nothing, and answers with a conflict, when any of
        /// those rows holds other members now or a named model is in a row
        /// not listed here (both checked before any rule), or when the
        /// planned change would move a model it does not name. The only
        /// model that may move unnamed is a row's namesake leaving as its row
        /// dissolves; a namesake that would join the row must be named.
        /// The Usage page sends it with every change, an Undo included.
        #[serde(default)]
        #[ts(
            optional,
            as = "Option<std::collections::BTreeMap<String, Vec<String>>>"
        )]
        seen_rows: Option<std::collections::BTreeMap<String, Vec<String>>>,
    },
    /// List persisted auto-resume schedules and limit history.
    ListResets,
    /// Cancel auto-resume for one thread.
    CancelResume {
        /// Thread whose schedule is cleared.
        thread_id: ThreadId,
    },
    /// Resume a scheduled thread immediately instead of waiting for its reset.
    ResumeNow {
        /// Thread to resume.
        thread_id: ThreadId,
    },
    /// List the models and accounts a limit-hit thread could fail over to.
    ///
    /// The daemon picks the default (`options.default`); the person may choose
    /// any entry of `options.options` for [`Self::FailOver`].
    ListFailoverOptions {
        /// Thread to inspect.
        thread_id: ThreadId,
    },
    /// Resume a limit-hit thread now on another model or account, instead of
    /// waiting for the reset.
    ///
    /// With no `model` the daemon's default is used. A named `model` (and
    /// optional `account`) must be one of the eligible options.
    FailOver {
        /// Thread to move.
        thread_id: ThreadId,
        /// Model to resume on, or `None` for the daemon's default.
        model: Option<String>,
        /// Account to prefer; only meaningful with `model`.
        account: Option<String>,
    },
    /// Replace the daemon-wide auto-resume policy.
    SetAutoResumePolicy {
        /// New policy.
        policy: crate::usage::AutoResumePolicy,
    },
    // ------------------------------------------------------------------
    // Scheduled tasks and webhook automations. The daemon owns the timer,
    // the journal and the webhook secret; clients read and edit tasks.
    // ------------------------------------------------------------------
    /// List every scheduled task on this host.
    ListSchedules,
    /// Create a scheduled task.
    CreateSchedule {
        /// The task to create.
        task: crate::ScheduleDraft,
    },
    /// Replace a scheduled task's editable fields.
    UpdateSchedule {
        /// Task to edit.
        task_id: crate::ScheduleTaskId,
        /// New fields.
        task: crate::ScheduleDraft,
        /// With hello.schedule_revision, the updated_at used to prepare this edit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expected_updated_at: Option<DateTime<Utc>>,
    },
    /// Delete a scheduled task and its run history.
    DeleteSchedule {
        /// Task to delete.
        task_id: crate::ScheduleTaskId,
    },
    /// Enable or disable a scheduled task.
    SetScheduleEnabled {
        /// Task to change.
        task_id: crate::ScheduleTaskId,
        /// Whether the clock or webhook may start it.
        enabled: bool,
    },
    /// Start a scheduled task once, without changing its next clock run.
    RunScheduleNow {
        /// Task to run.
        task_id: crate::ScheduleTaskId,
    },
    /// Read a task's bounded run history, newest first.
    ListScheduleRuns {
        /// Task whose history to read.
        task_id: crate::ScheduleTaskId,
    },
    /// Replace a webhook task's URL path, invalidating the old one.
    ///
    /// The answer carries the new path, because a path is only ever revealed
    /// through this admin request or [`Self::GetScheduleWebhookUrl`].
    RotateScheduleWebhook {
        /// Task to rotate.
        task_id: crate::ScheduleTaskId,
    },
    /// Reveal a webhook task's secret URL path to an admin.
    GetScheduleWebhookUrl {
        /// Task whose path to read.
        task_id: crate::ScheduleTaskId,
    },
    // ------------------------------------------------------------------
    // Forge (pull request) operations. Credentials stay in the daemon's
    // secret store; every request names an account or lets the daemon pick
    // the only matching one.
    // ------------------------------------------------------------------
    /// List configured forge accounts and their capabilities.
    ForgeListAccounts,
    /// Add a forge account from a token the user just supplied.
    ///
    /// The daemon validates the token against the forge before storing it, so
    /// a typo is reported here rather than on the first PR fetch. `token` is
    /// never echoed back in a response, an event or an audit entry.
    ForgeAddAccount {
        /// Forge implementation.
        forge: crate::forge::ForgeKind,
        /// Public web base URL (`https://github.com`, `https://ghe.example.com`).
        base_url: String,
        /// Personal access token or OAuth access token.
        token: String,
        /// Login to record; the daemon discovers it when omitted.
        username: Option<String>,
        /// Where the token came from.
        source: crate::forge::ForgeCredentialSource,
        /// Repository the token was granted for, when the client already knows
        /// one (a detected workspace remote).
        ///
        /// Repository, project and workspace access tokens for Bitbucket Cloud
        /// cannot call `/user` or `/user/workspaces`, so the daemon validates
        /// them against this repository instead. `None` means no repository is
        /// known; such tokens then need a detected repository to be added.
        #[serde(default)]
        repository: Option<crate::forge::ForgeRepoRef>,
    },
    /// Remove a forge account and its stored token.
    ForgeRemoveAccount {
        /// Account to remove.
        account_id: String,
    },
    /// Start GitHub's OAuth device authorization grant.
    ///
    /// Only GitHub supports this. The daemon must have a client id configured
    /// (`REIN_GITHUB_CLIENT_ID`); otherwise the request fails with a hint.
    ForgeDeviceFlowStart {
        /// Public base URL; only `https://github.com` supports the grant.
        base_url: Option<String>,
    },
    /// Poll one device authorization started by [`Self::ForgeDeviceFlowStart`].
    ForgeDeviceFlowPoll {
        /// Opaque flow id returned by the start request.
        flow_id: String,
    },
    /// Connect through a login a forge's own CLI already holds.
    ///
    /// The daemon only runs this after an explicit client action; nothing is
    /// imported at startup. A token is validated, stored, and never echoed.
    /// Cursor Origin hands over no token: the account uses the CLI itself.
    ForgeImportCli {
        /// Which CLI to read: GitHub (`gh`), GitLab (`glab`), GitCafe
        /// (`cafe`), Cursor Origin (`origin`) or TanStack Source (`src`).
        forge: crate::forge::ForgeKind,
        /// Self-hosted hostname the CLI knows about, when not the public one.
        base_url: Option<String>,
    },
    /// Detect the forge, owner and repository from a workspace's git remotes.
    ForgeDetectRepo {
        /// Absolute workspace path on this host.
        workspace: String,
    },
    /// List pull requests for one repository.
    ForgeListPrs {
        /// Account to use; the daemon picks the only matching one when omitted.
        account_id: Option<String>,
        /// Repository to query.
        repo: crate::forge::ForgeRepoRef,
        /// Which PRs to return.
        filter: crate::forge::ForgePrFilter,
        /// Page number, starting at 1.
        page: u32,
    },
    /// What the forge says about one repository: its default branch and,
    /// for a fork, the repository it was forked from. The git button asks
    /// this for the repository a branch is pushed to, and opens a pull
    /// request on the parent only when the forge confirms it. The daemon
    /// keeps a successful answer for the session.
    ForgeRepoInfo {
        /// Account to use; the daemon picks the only matching one when omitted.
        account_id: Option<String>,
        /// Repository to describe.
        repo: crate::forge::ForgeRepoRef,
    },
    /// Fetch one pull request's detail.
    ForgeGetPr {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// Fetch one page of a pull request's diff.
    ForgeGetPrDiff {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// Page number, starting at 1.
        page: u32,
        /// Files per page; the daemon clamps it.
        per_page: Option<u32>,
    },
    /// List general comments, inline review threads and reviews.
    ForgeListPrComments {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// List checks, jobs or commit statuses for the PR's head commit.
    ForgeListChecks {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// List a PR's commits, oldest first.
    ForgeListPrCommits {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// Re-run a PR's failed checks, then return the refreshed checks.
    ///
    /// Only where `ForgeChecks.rerun.supported` says so; elsewhere the daemon
    /// answers `unsupported` with the reason.
    ForgeRerunChecks {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// Commit whose failed checks the person saw. The daemon then re-runs
        /// that commit's checks only, and refuses with `conflict` once the
        /// PR's head is another one. Without it the newest commit's are
        /// re-run. Sent only where `ForgeChecks.rerun.at_head` says that the
        /// daemon reads it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expected_head: Option<String>,
    },
    /// Read what this account can do to a PR now: merge, close, update its
    /// branch and the rest of its lifecycle. The daemon answers `unsupported`
    /// for a forge it has no such actions for.
    ForgeGetPrLifecycle {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// Perform one lifecycle action on a PR.
    ///
    /// The daemon reads the PR's lifecycle again first and refuses an action
    /// it no longer offers. An action decided from the code is also refused
    /// once the head is no longer `expected_head`.
    ForgeApplyPrLifecycle {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// `ForgePrLifecycle.head_sha` as the person saw it.
        expected_head: String,
        /// The action.
        action: crate::pull_request_actions::ForgePrLifecycleAction,
    },
    /// Read what this account can do to a PR's discussion now: edit its text
    /// and comments, react, change reviewers and labels, review and resolve
    /// threads. The daemon answers `unsupported` for a forge it cannot do
    /// this on.
    ForgeGetPrReviewTools {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// List the reviewers or labels a PR can get.
    ForgeListPrChoices {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// Reviewers or labels.
        kind: crate::pull_request_review::ForgePrChoiceKind,
        /// Only matches of this text. The forge may ignore it.
        query: String,
    },
    /// Change a PR's text, comments, reactions, reviewers or labels, submit a
    /// review, or resolve a thread.
    ///
    /// The daemon reads what the change replaces or judges again first, and
    /// refuses it with `conflict` when that is not what the person saw.
    ForgeWritePr {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// The change.
        write: crate::pull_request_review::ForgePrWrite,
    },
    /// List the CI artifacts of one commit of a PR. The daemon answers
    /// `unsupported` for a forge whose artifacts it does not read.
    ForgeListPrArtifacts {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// Full SHA of one of the PR's commits; `None` for its head.
        revision: Option<String>,
    },
    /// List the files in one artifact, which downloads it to the daemon.
    ForgeOpenPrArtifact {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// `ForgeArtifacts.revision` it was listed under.
        revision: String,
        /// `ForgeArtifact.artifact_id`.
        artifact_id: String,
    },
    /// Read one part of a file in an artifact.
    ForgeReadPrArtifact {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// `ForgeArtifacts.revision` it was listed under.
        revision: String,
        /// `ForgeArtifact.artifact_id`.
        artifact_id: String,
        /// `ForgeArtifactEntry.path`, or a path a page in it refers to.
        path: String,
        /// `0`, then each part's `next_offset`.
        #[ts(type = "number")]
        offset: u64,
    },
    /// Read the stack of open PRs that depend on each other around one PR. The
    /// daemon answers `unsupported` where there is none to read.
    ForgeGetPrStack {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// Any PR of the stack.
        number: u32,
    },
    /// Rebase every layer of a stack onto the one below it and update their
    /// branches on the forge, all of them or none.
    ///
    /// Needs a project on this host that checks the repository out. Refused
    /// unless `pins` names every layer exactly as it is now.
    ForgeRestackPrs {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// Any PR of the stack.
        number: u32,
        /// `ForgePrStack.base_branch` as the person saw it.
        base_branch: String,
        /// Every layer as the person saw it.
        pins: Vec<crate::pull_request_stacks::ForgeStackPin>,
    },
    /// Merge the bottom layers of a stack, one after the other.
    ///
    /// It stops at the first layer that cannot merge. The answer says what
    /// each layer became.
    ForgeMergePrStack {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// `ForgePrStack.base_branch` as the person saw it.
        base_branch: String,
        /// The layers to merge as the person saw them, bottom first.
        pins: Vec<crate::pull_request_stacks::ForgeStackPin>,
        /// How each of them merges.
        method: crate::pull_request_actions::ForgeLifecycleMergeMethod,
    },
    /// Reply in an existing review thread, or to a general comment.
    ///
    /// `thread_id` is the normalised thread/discussion id from
    /// `ForgeListPrComments`; forges without nested replies post a general
    /// comment instead and say so in their capabilities.
    ForgeReply {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// Thread or discussion id, when replying to a review thread.
        thread_id: Option<String>,
        /// Comment being replied to.
        comment_id: String,
        /// Markdown body.
        body: String,
    },
    /// Create a general PR comment.
    ForgeComment {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// Markdown body.
        body: String,
    },
    /// What the account can do on a pull request now, and why not
    /// (ADR-266). Only a daemon whose `hello` reports `pr_actions`
    /// understands this, `ForgeActOnPr` and `StartOnPullRequest`.
    ForgePrActions {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// Take one action on a pull request (ADR-266): merge, review, close,
    /// reopen, mark ready, or resolve a thread.
    ///
    /// Pinned to the commit the person looked at: when the head has moved
    /// since, the daemon sends nothing and answers `conflict`. Answered with
    /// [`crate::ResponseBody::ForgePrActed`].
    ForgeActOnPr {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// The head commit the person saw.
        head_sha: String,
        /// What to do.
        action: crate::forge::ForgePrAction,
    },
    /// Start a thread on an existing pull request, in its own worktree
    /// (ADR-266).
    ///
    /// The worktree is on a new branch at the head commit the person saw; no
    /// local branch is reset or reused. The pull request's context follows
    /// the thread's prompt, and the pull request is linked to it. A request
    /// of its own rather than a field of `CreateThread`: a daemon that does
    /// not know it refuses it instead of starting in the project's checkout.
    /// Answered with [`crate::ResponseBody::ThreadCreated`].
    StartOnPullRequest {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// The head commit the person saw.
        head_sha: String,
        /// The `create_thread` to run; its worktree fields are ignored.
        thread: Box<ClientRequest>,
    },
    /// Open a pull request from a thread's branch.
    ///
    /// The daemon resolves the thread's workspace, detects its forge remote,
    /// pushes the branch when the remote does not already have it, then asks
    /// the forge to open the PR. The caller owns title and body generation.
    ForgeOpenPr {
        /// Thread whose branch becomes the PR head.
        thread_id: ThreadId,
        /// Explicit repository; detected from the workspace when omitted.
        repo: Option<crate::forge::ForgeRepoRef>,
        /// PR title.
        title: String,
        /// PR body.
        body: String,
        /// Target branch.
        base: String,
        /// Open as a draft.
        #[serde(default)]
        draft: bool,
        /// Allow long pre-push hooks with hello.long_push.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[ts(as = "Option<bool>", optional)]
        long_push: bool,
        /// The branch and remote the client decided from; the daemon refuses
        /// the open (and its push) when the workspace no longer matches. `None` skips the
        /// check (the panel's own buttons act on whatever is checked out).
        #[serde(default)]
        #[ts(optional)]
        expect: Option<crate::git_actions::GitTarget>,
    },
    // ------------------------------------------------------------------
    // Issues. Same accounts and clients as pull requests; Linear keeps its
    // own connection because its model (teams, workflow states) differs.
    // ------------------------------------------------------------------
    /// List a repository's issues.
    ForgeListIssues {
        /// Account to use; the only matching one when omitted.
        account_id: Option<String>,
        /// Repository to query.
        repo: crate::forge::ForgeRepoRef,
        /// Which issues to return.
        filter: crate::issues::ForgeIssueFilter,
        /// Page number, starting at 1.
        page: u32,
        /// The tracker's own search text, when non-empty.
        #[serde(default)]
        query: Option<String>,
    },
    /// Read one issue.
    ForgeGetIssue {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// Issue number.
        number: u32,
    },
    /// Read one issue's comments.
    ForgeListIssueComments {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// Issue number.
        number: u32,
        /// Provider continuation from the previous page, carried unchanged.
        #[serde(default)]
        cursor: Option<String>,
    },
    /// Post a comment on an issue.
    ForgeCommentIssue {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// Issue number.
        number: u32,
        /// Markdown body.
        body: String,
    },
    /// Change an issue's title, body, labels, assignees or state.
    ForgeUpdateIssue {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// Issue number.
        number: u32,
        /// Fields to change; the rest stay as they are.
        update: crate::issues::ForgeIssueUpdate,
    },
    /// File a new issue. Answered with
    /// [`crate::ResponseBody::ForgeIssue`]; the tracker may leave out labels
    /// or assignees the account cannot set, so the answer says what it kept.
    ForgeCreateIssue {
        /// Account to use.
        account_id: Option<String>,
        /// Repository, which a project on this computer must own.
        repo: crate::forge::ForgeRepoRef,
        /// The issue.
        issue: crate::issues::NewIssue,
    },
    /// File a new issue in the Linear team a project chose. Answered with
    /// [`crate::ResponseBody::LinearIssue`].
    LinearCreateIssue {
        /// Refuse creation if this destination has changed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expected: Option<crate::issues::LinearTeamChoice>,
        /// rein project id.
        project_id: String,
        /// The issue.
        issue: crate::issues::NewIssue,
    },
    /// List this computer's saved issue filters.
    ListIssueFilters,
    /// Save a named issue filter, or change one. Answered with every filter.
    SaveIssueFilter {
        /// Filter to change; a new one when omitted.
        #[serde(default)]
        filter_id: Option<String>,
        /// Its name. Two filters cannot share one.
        name: String,
        /// Which issues it lists.
        filter: crate::issues::ForgeIssueFilter,
        /// The tracker's own search text.
        #[serde(default)]
        query: Option<String>,
    },
    /// Delete a saved issue filter. Answered with the remaining ones.
    DeleteIssueFilter {
        /// Filter to delete.
        filter_id: String,
    },
    /// List connected Linear workspaces (never the keys).
    LinearListAccounts,
    /// Validate an API key against Linear and store it.
    LinearConnect {
        /// Linear personal API key.
        api_key: String,
    },
    /// Forget a Linear connection and its key.
    LinearRemoveAccount {
        /// Connection to remove.
        account_id: String,
    },
    /// List the teams one Linear workspace exposes.
    LinearListTeams {
        /// Connection to use.
        account_id: String,
    },
    /// The Linear team chosen for each project.
    LinearProjectTeams,
    /// Attach a Linear team to a project, or detach it with `team: None`.
    LinearSetProjectTeam {
        /// rein project id.
        project_id: String,
        /// Chosen connection and team.
        #[serde(default)]
        team: Option<crate::issues::LinearProjectTeam>,
    },
    /// List the issues of the team a project chose.
    LinearListIssues {
        /// rein project id.
        project_id: String,
        /// Open, closed or every issue.
        filter: crate::issues::ForgeIssueFilter,
        /// Cursor returned by the previous page.
        #[serde(default)]
        cursor: Option<String>,
        /// Search text, when the tracker should search.
        #[serde(default)]
        query: Option<String>,
    },
    /// Read one Linear issue and its comments.
    LinearGetIssue {
        /// Connection to read with.
        account_id: String,
        /// Linear issue id.
        issue_id: String,
        /// Provider continuation for the next comment page.
        #[serde(default)]
        comments_after: Option<String>,
    },
    /// Comment on a Linear issue.
    LinearCommentIssue {
        /// Connection to comment with.
        account_id: String,
        /// Linear issue id.
        issue_id: String,
        /// Markdown body.
        body: String,
    },
    /// List connected Jira Cloud accounts (never the tokens), with what Jira's
    /// tracker can do.
    JiraListAccounts,
    /// Validate an API token against a Jira Cloud site and store it. The same
    /// site and email again replaces that connection's token.
    JiraConnect {
        /// The site's address, or its name (`acme`).
        site: String,
        /// The Atlassian account's email.
        email: String,
        /// Atlassian API token.
        api_token: String,
    },
    /// Forget a Jira connection, its token and the project choices using it.
    JiraRemoveAccount {
        /// Connection to remove.
        account_id: String,
    },
    /// List the Jira projects one connection can browse.
    JiraListProjects {
        /// Connection to use.
        account_id: String,
    },
    /// The Jira project chosen for each rein project.
    JiraProjectBindings,
    /// Attach a Jira project to a rein project, or detach it with
    /// `choice: None`. Answered with every binding.
    JiraSetProjectBinding {
        /// rein project id.
        project_id: String,
        /// Chosen connection and Jira project.
        #[serde(default)]
        choice: Option<crate::jira::JiraProjectChoice>,
    },
    /// List the issue types a new issue can have in a project's Jira project.
    JiraListIssueTypes {
        /// rein project id.
        project_id: String,
    },
    /// List the issues of a project's Jira project.
    JiraListIssues {
        /// rein project id.
        project_id: String,
        /// Which issues to return.
        filter: crate::issues::ForgeIssueFilter,
        /// Cursor returned by the previous page.
        #[serde(default)]
        cursor: Option<String>,
        /// Words to search for. Never read as JQL.
        #[serde(default)]
        query: Option<String>,
    },
    /// Read one Jira issue, a page of its comments and its workflow moves.
    JiraGetIssue {
        /// Connection to read with.
        account_id: String,
        /// Jira issue id or key.
        issue_id: String,
        /// Continuation for the next comment page.
        #[serde(default)]
        comments_after: Option<String>,
    },
    /// File a new issue in a project's Jira project. Answered with
    /// [`crate::ResponseBody::JiraIssue`].
    JiraCreateIssue {
        /// Refuse creation if this destination has changed.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expected: Option<crate::jira::JiraProjectChoice>,
        /// rein project id.
        project_id: String,
        /// The issue.
        issue: crate::issues::NewIssue,
        /// Issue type id or name; the project's `Task`, else its first type,
        /// when omitted.
        #[serde(default)]
        issue_type: Option<String>,
    },
    /// Change a Jira issue's title, description, labels, assignee or state.
    JiraUpdateIssue {
        /// Connection to write with.
        account_id: String,
        /// Jira issue id or key.
        issue_id: String,
        /// Fields to change; the rest stay as they are.
        update: crate::issues::ForgeIssueUpdate,
    },
    /// Move a Jira issue through one of its workflow's transitions.
    JiraTransitionIssue {
        /// Connection to write with.
        account_id: String,
        /// Jira issue id or key.
        issue_id: String,
        /// Transition id from [`crate::jira::JiraIssue::transitions`].
        transition_id: String,
    },
    /// Comment on a Jira issue.
    JiraCommentIssue {
        /// Connection to comment with.
        account_id: String,
        /// Jira issue id or key.
        issue_id: String,
        /// Markdown body.
        body: String,
        /// Who may read it. A Jira Service Management issue refuses a comment
        /// without one, and any other issue refuses a comment with one, so
        /// nothing is ever posted for an audience nobody chose.
        #[serde(default)]
        visibility: Option<crate::jira::JiraCommentVisibility>,
    },
    /// Link an issue to a thread. Linking reads it once so the answer carries
    /// its current state, and keeps the link in the journal across a restart.
    LinkIssue {
        /// Thread that will hold the link.
        thread_id: ThreadId,
        /// Account to read with; the matching one when omitted.
        account_id: Option<String>,
        /// Tracker coordinates.
        scope: crate::issues::IssueScope,
        /// Forge issue number, or the Linear or Jira issue id.
        issue_id: String,
    },
    /// Remove an issue link from a thread.
    UnlinkIssue {
        /// Thread that holds the link.
        thread_id: ThreadId,
        /// Tracker coordinates.
        scope: crate::issues::IssueScope,
        /// Forge issue number, or the Linear or Jira issue id.
        issue_id: String,
    },
    /// List a thread's linked issues with their latest tracker state.
    ListThreadIssues {
        /// Thread to list.
        thread_id: ThreadId,
    },
    // ------------------------------------------------------------------
    // Git actions for a thread.
    // ------------------------------------------------------------------
    /// Read the thread workspace's branch, upstream, counts and paths.
    GitStatus {
        /// Thread whose workspace is read.
        thread_id: ThreadId,
        /// Receive invalidations with hello.workspace_updates.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[ts(as = "Option<bool>", optional)]
        updates: bool,
    },
    /// Stage what was asked and commit it.
    ///
    /// Without `paths` the commit records the index. `include_unstaged` stages
    /// tracked changes and new files first. With `paths`, only those files are
    /// committed (`git commit --only`): other staged work stays staged, and the
    /// "nothing to commit" answer covers exactly the named paths. When git
    /// would record any other file with them, the commit is refused; only what
    /// a hook stages is added. A detached
    /// `HEAD`, an in-progress rebase, merge or cherry-pick, or an empty index is
    /// refused with a message that names the reason.
    GitCommit {
        /// Thread whose workspace is committed.
        thread_id: ThreadId,
        /// Commit message, used verbatim.
        message: String,
        /// Stage unstaged changes before committing.
        #[serde(default)]
        include_unstaged: bool,
        /// Workspace-relative files to commit; `None` commits everything. A
        /// folder's name chooses none of the files in it.
        #[serde(default)]
        paths: Option<Vec<String>>,
        /// Chosen files the panel said would be taken whole in a staged-only commit. Older apps omit this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        whole: Option<Vec<String>>,
        /// The branch and remote the client decided from; the daemon refuses
        /// the write when the workspace no longer matches. `None` skips the
        /// check (the panel's own buttons act on whatever is checked out).
        #[serde(default)]
        #[ts(optional)]
        expect: Option<crate::git_actions::GitTarget>,
    },
    /// Push the thread branch to its upstream, or set one on `origin`.
    ///
    /// A push is never forced.
    GitPush {
        /// Thread whose branch is pushed.
        thread_id: ThreadId,
        /// Create an upstream on `origin` when the branch has none.
        #[serde(default)]
        set_upstream: bool,
        /// Allow long pre-push hooks with hello.long_push.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[ts(as = "Option<bool>", optional)]
        long_push: bool,
        /// The branch and remote the client decided from; the daemon refuses
        /// the write when the workspace no longer matches. `None` skips the
        /// check (the panel's own buttons act on whatever is checked out).
        #[serde(default)]
        #[ts(optional)]
        expect: Option<crate::git_actions::GitTarget>,
    },
    /// Fetch the branch the thread's branch is pushed to, and that remote's
    /// default branch, so a status counts what the remote has now.
    ///
    /// Answered with `GitStatus`. The daemon fetches at most once a minute
    /// for a branch and less often while the remote fails; a fetch that is
    /// not due or fails still answers with the status. Sent only to a daemon
    /// whose status says `can_pull`.
    GitFetch {
        /// Thread whose workspace is fetched.
        thread_id: ThreadId,
    },
    /// Fast-forward the thread branch to the remote branch it is pushed to.
    ///
    /// Answered with `GitStatus`. Never merges, rebases or stashes: a branch
    /// that diverged, local edits the new commits would overwrite, and a turn
    /// running in the checkout are refused. Sent only to a daemon whose status
    /// says `can_pull`.
    GitPull {
        /// Thread whose branch is pulled.
        thread_id: ThreadId,
        /// The branch and remote the client decided from, as for `GitPush`.
        #[serde(default)]
        #[ts(optional)]
        expect: Option<crate::git_actions::GitTarget>,
    },
    /// Switch the thread workspace to a new branch at `HEAD`, keeping the
    /// index and every file as they are.
    ///
    /// Answered with `GitStatus`. The branch that was checked out keeps its
    /// commits. Refused while another thread's turn runs in the checkout. Sent
    /// only to a daemon whose status names a `suggested_branch`.
    GitCreateBranch {
        /// Thread whose workspace is switched.
        thread_id: ThreadId,
        /// The new branch's name.
        name: String,
        /// The branch and remote the client decided from, as for `GitPush`.
        #[serde(default)]
        #[ts(optional)]
        expect: Option<crate::git_actions::GitTarget>,
    },
    /// Check the thread's removed worktree out again, at the path and on the
    /// branch it had (ADR-264).
    ///
    /// Answered with `GitStatus`. A path that exists is never written to, and
    /// a branch checked out elsewhere stays there: both are refused. Sent only
    /// to a daemon whose status has a `missing_worktree`.
    RestoreWorktree {
        /// Thread whose worktree is gone.
        thread_id: ThreadId,
        /// Make the deleted branch again at this commit, the one
        /// `BranchGone` names.
        #[serde(default)]
        #[ts(optional)]
        commit: Option<String>,
        /// Use what a checkout that was cut short left as it is, and run nothing
        /// more in it: the `InterruptedWorktree::identity` the person was shown.
        /// Sent only to a daemon that named one.
        #[serde(default)]
        #[ts(optional)]
        use_as_it_is: Option<String>,
    },
    /// Run the setup a fork's checkout was made without: its checkout hook,
    /// its submodules and its `rein.json` setup (ADR-266).
    ///
    /// Answered with `GitStatus` once the hook and the submodules are done.
    /// The worktree is like any other from then on. Sent only to a daemon
    /// whose status says `setup_held`.
    SetUpWorktree {
        /// Thread whose worktree is set up.
        thread_id: ThreadId,
    },
    /// Write a commit message from the staged diff and recent subjects.
    ///
    /// The mode lives in Settings → Source control. Off returns an empty
    /// string and starts no model job; nothing is committed.
    GenerateGitCommitMessage {
        /// Thread whose workspace the diff comes from.
        thread_id: ThreadId,
        /// Describe the diff that would be committed with unstaged changes
        /// included. Does not stage anything.
        #[serde(default)]
        include_unstaged: bool,
        /// Workspace-relative files the commit would include, as in
        /// `GitCommit`.
        #[serde(default)]
        paths: Option<Vec<String>>,
        /// Chosen files the panel said would be taken whole in a staged-only commit. Older apps omit this.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        whole: Option<Vec<String>>,
        /// When no model can write the text (generation is off, the thread's
        /// agent is not supported, or none is installed), write a plain one
        /// from the change instead of answering empty. The reply says so.
        #[serde(default)]
        fallback: bool,
        /// The target to check before and after collecting the input. Older apps omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expect: Option<crate::git_actions::GitTarget>,
    },
    /// Write a pull request title and body from a thread's commits and diff.
    ///
    /// Nothing is pushed or opened.
    GeneratePullRequestText {
        /// Thread whose branch is summarised.
        thread_id: ThreadId,
        /// Branch the pull request would target; `None` uses the detected
        /// default branch.
        #[serde(default)]
        base: Option<String>,
        /// The remote whose copy of `base` the branch is compared with: a
        /// fork's main project, once the forge confirmed it. `None` uses the
        /// push remote, as before.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        base_remote: Option<String>,
        /// When no model can write the text (generation is off, the thread's
        /// agent is not supported, or none is installed), write a plain one
        /// from the change instead of answering empty. The reply says so.
        #[serde(default)]
        fallback: bool,
        /// The target to check before and after collecting the input. Older apps omit it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expect: Option<crate::git_actions::GitTarget>,
    },
    /// Hand a pull request's unresolved threads and failing checks to an agent.
    ///
    /// With `thread_id` the daemon appends the context as a user message and
    /// starts a turn. Without one it creates a thread from `target` and sends
    /// the same context as the first prompt.
    ForgeHandPrToAgent {
        /// Account to use.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
        /// Existing thread to update.
        thread_id: Option<ThreadId>,
        /// Creation target when `thread_id` is absent.
        target: Option<crate::forge::ForgeAgentTarget>,
        /// Hand over only this review thread instead of the whole pull
        /// request. An older daemon ignores it and hands over everything.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        review_thread_id: Option<String>,
    },
    /// Link a pull request to a thread.
    ///
    /// Linking reads the PR once from the forge so the answer carries its
    /// current state, and keeps the link in the thread journal across a restart.
    LinkPullRequest {
        /// Thread that will hold the link.
        thread_id: ThreadId,
        /// Account to read the PR with; the matching account when omitted.
        account_id: Option<String>,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// Remove a pull request link from a thread, ending any watch on it.
    UnlinkPullRequest {
        /// Thread that holds the link.
        thread_id: ThreadId,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// List a thread's linked pull requests with their latest forge state.
    ListThreadPullRequests {
        /// Thread to list.
        thread_id: ThreadId,
    },
    /// Threads that link to one pull request, for the PR page.
    ListPrThreads {
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// Watch a linked pull request so the agent wakes when it changes.
    ///
    /// The watch is daemon memory: links survive a restart, watches do not.
    WatchPullRequest {
        /// Thread that will be woken.
        thread_id: ThreadId,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// Stop watching a linked pull request.
    UnwatchPullRequest {
        /// Thread that watches it.
        thread_id: ThreadId,
        /// Repository.
        repo: crate::forge::ForgeRepoRef,
        /// PR number.
        number: u32,
    },
    /// One cross-harness subagent operation (ADR-038).
    ///
    /// Like [`ClientRequest::Mcp`], every operation rides this single envelope
    /// so the delegation surface grows without new top-level discriminants.
    Subagent {
        /// Operation to perform.
        request: crate::subagents::SubagentRequest,
    },
    // ------------------------------------------------------------------
    // Harness CLI versions and updates.
    // ------------------------------------------------------------------
    /// Report each harness CLI's installed and available version.
    ///
    /// The latest version comes from the npm registry and is cached for a few
    /// hours. An offline registry is reported as unknown, never as an error.
    ListHarnessVersions,
    /// Report the models each harness can run on this host.
    ///
    /// The daemon detects every installed harness's models at startup and
    /// answers from that cache at once. A harness that has never been read is
    /// returned as `detecting` and its list arrives as a
    /// [`crate::ServerFrame::HarnessModelsEvent`]. `refresh` re-detects in the
    /// background (one harness, or all when `harness` is omitted); the reply
    /// still comes from the cache, marked `refreshing`.
    ///
    /// rein 1.2.0 clients send `{host, harness}` and read the flat `models`
    /// of the reply; both still work.
    ListHarnessModels {
        /// Host whose harnesses to read; it must be this daemon's own host.
        /// Omitted means this daemon's host.
        #[serde(default)]
        host: Option<HostId>,
        /// Re-detect instead of only reading the cache.
        #[serde(default)]
        refresh: bool,
        /// Limit the reply (and any refresh) to one harness.
        #[serde(default)]
        harness: Option<HarnessKind>,
        /// With `harness` omitted or `acp`, limit the reply (and any refresh)
        /// to this one configured ACP agent.
        #[serde(default)]
        #[ts(optional)]
        agent_id: Option<String>,
    },
    /// List the commands and skills a harness offers, for the composer's `/`
    /// menu.
    ///
    /// Answered with [`crate::ResponseBody::HarnessCommands`]. With
    /// `thread_id`, what that thread's live session advertised comes first;
    /// otherwise the daemon reads the harness's own command list and the
    /// skill and command files it loads, for `workspace_path` when given. A
    /// harness that reports nothing answers an empty list.
    ListHarnessCommands {
        /// Host whose harness to read; it must be this daemon's own host.
        /// Omitted means this daemon's host.
        #[serde(default)]
        #[ts(optional)]
        host: Option<HostId>,
        /// The harness to ask.
        harness: HarnessKind,
        /// With `acp`, the configured agent.
        #[serde(default)]
        #[ts(optional)]
        agent_id: Option<String>,
        /// The folder the prompt will run in, so project commands and skills
        /// are included.
        #[serde(default)]
        #[ts(optional)]
        workspace_path: Option<String>,
        /// The thread the composer belongs to, when there is one.
        #[serde(default)]
        #[ts(optional)]
        thread_id: Option<ThreadId>,
    },
    /// Show, set, clear, pause or resume a thread's goal (ADR-144).
    ///
    /// Answered with [`crate::ResponseBody::ThreadGoal`]. Applies at once,
    /// never queued: a new goal or a resume stops the running turn first, and
    /// a clear or a pause stops it only while the goal is the work under way.
    /// Refused for a harness without goals, and a pause or resume for a goal
    /// the harness pursues itself (Claude Code). A daemon that answers
    /// `goals` on [`crate::ResponseBody::HarnessCommands`] takes it.
    ThreadGoal {
        /// Thread.
        thread_id: ThreadId,
        /// What to do.
        command: crate::GoalCommand,
    },
    /// Update one harness CLI and stream its output as events.
    ///
    /// Refused while that harness has an active turn. The command runs with no
    /// shell and arguments passed as an array.
    UpdateHarness {
        /// Harness to update.
        harness: HarnessKind,
    },
    /// Report each harness this daemon can run: installed or not, signed in
    /// or not, the vendor installer it would run, and any setup step in
    /// progress (ADR-116). Answered with
    /// [`crate::ResponseBody::HarnessSetup`].
    GetHarnessSetup,
    /// Install a missing harness CLI with its vendor's own installer.
    ///
    /// Answered with `Ack` once the command started; its output and result
    /// follow as [`crate::ServerFrame::HarnessSetupEvent`] frames on the
    /// `hosts` topic. One step per harness at a time; refused when the CLI is
    /// already installed or rein knows no installer for this platform.
    InstallHarness {
        /// Harness to install.
        harness: HarnessKind,
    },
    /// Start the harness CLI's own sign-in (ADR-116).
    ///
    /// The sign-in link (and device code) arrives as a `prompt` event; a code
    /// the vendor's page shows is sent back with
    /// [`Self::SubmitHarnessSignInCode`]. Ends with a `finished` event.
    SignInHarness {
        /// Harness to sign in.
        harness: HarnessKind,
        /// The person's browser runs on this computer, so the CLI's own
        /// localhost callback can finish the sign-in with no code to copy.
        #[serde(default)]
        same_machine: bool,
    },
    /// Send the code the vendor's sign-in page showed to the running sign-in.
    SubmitHarnessSignInCode {
        /// Harness being signed in.
        harness: HarnessKind,
        /// The code, as pasted.
        code: String,
    },
    /// Stop a running install or sign-in. The command and its children are
    /// killed; a `finished` event with `cancelled` follows.
    CancelHarnessSetup {
        /// Harness whose step to stop.
        harness: HarnessKind,
    },
    /// Check for and download a newer rein for this machine (ADR-095).
    ///
    /// Answered with [`crate::ResponseBody::HostUpdate`] once admitted or
    /// refused; progress follows as `HostUpdateEvent` frames on the `hosts`
    /// topic, ending in `ready_to_install`, `up_to_date` or `failed`. One
    /// update per machine at a time.
    PrepareHostUpdate {
        /// Chosen by the client; every progress frame carries it.
        request_id: String,
    },
    /// Install what `PrepareHostUpdate` prepared under the same id.
    ///
    /// The daemon then stops and comes back on the new version. Refused
    /// after the preparation expired or was replaced, and while turns run or
    /// terminals are open unless the person agreed to stop them.
    CommitHostUpdate {
        /// The id of the preparation.
        request_id: String,
        /// The person agreed to stop running turns on that machine.
        #[serde(default)]
        stop_running_turns: bool,
        /// The person agreed to end its open terminals. Absent from a client
        /// that does not know they are counted: `stop_running_turns` then
        /// answers for them too.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        stop_terminals: Option<bool>,
    },
    /// Cancel a preparation that has not been committed.
    CancelHostUpdate {
        /// The id of the preparation.
        request_id: String,
    },
    /// Close this machine to new harness installs and updates for a restart
    /// of rein about to happen here: the desktop app restarting into its own
    /// update stops this daemon (ADR-161). The count and the closing are one
    /// step, as a host update's commit takes them, so nothing new starts
    /// between them and the stop. Refused while installs run or wait.
    ///
    /// Answered with [`crate::ResponseBody::InstallHold`]. The hold ends with
    /// [`Self::ReleaseInstallHold`], or by itself after a minute.
    HoldInstallsForRestart {
        /// Chosen by the client; the release names it.
        hold_id: String,
    },
    /// Opens the machine again after a restart that did not happen.
    ReleaseInstallHold {
        /// The hold's id.
        hold_id: String,
    },
    // ------------------------------------------------------------------
    // User-configured ACP agents.
    // ------------------------------------------------------------------
    /// List the local ACP agents configured on this daemon.
    ///
    /// Environment values are masked. Needs only the `view` scope.
    ListAcpAgents,
    /// Read one configuration with its real environment values.
    ///
    /// Admin-only: a value can be a credential, and the edit form is the only
    /// surface that needs it.
    GetAcpAgent {
        /// Instance id to read.
        id: String,
    },
    /// Add a local ACP agent.
    ///
    /// The daemon validates the id, command, arguments and environment and
    /// writes the list in its data directory. It does not run the command.
    AddAcpAgent {
        /// Configuration to persist.
        agent: crate::acp_agent::AcpAgentSpec,
    },
    /// Replace one configured ACP agent.
    UpdateAcpAgent {
        /// Instance id being changed.
        id: String,
        /// New configuration. `agent.id` must match `id`.
        agent: crate::acp_agent::AcpAgentSpec,
    },
    /// Remove one configured ACP agent. Threads keep their history.
    RemoveAcpAgent {
        /// Instance id to remove.
        id: String,
    },
    /// Start one configured agent and report what it advertises.
    ///
    /// This runs third-party code once (the ACP handshake and one
    /// `session/new`) and then stops it. Nothing about the process is kept.
    ProbeAcpAgent {
        /// Instance id to probe.
        id: String,
    },
    /// List the agents rein knows by name, and whether this host has them.
    ///
    /// Starts nothing. Answered with [`crate::ResponseBody::ProviderCatalog`].
    ListProviderCatalog,
    /// List the public ACP registry as it applies to this host.
    ///
    /// Asks the registry over the network, so it is admin-only like the
    /// install. Answered with [`crate::ResponseBody::AcpRegistry`].
    ListAcpRegistry {
        /// Read it again instead of answering with a list read moments ago.
        #[serde(default)]
        refresh: bool,
    },
    /// Say exactly what installing one registry agent would download, run and
    /// start. Installs nothing.
    ///
    /// Answered with [`crate::ResponseBody::AcpRegistryPlan`].
    PlanAcpRegistryInstall {
        /// Registry id.
        registry_id: String,
    },
    /// Carry out a plan a person confirmed, and add its agent.
    ///
    /// A plan can be used once, for half an hour. Answered with
    /// [`crate::ResponseBody::AcpAgent`] when the install finished.
    InstallAcpRegistryAgent {
        /// The plan's `confirmation`.
        confirmation: String,
    },
    // ------------------------------------------------------------------
    // Worktrees.
    // ------------------------------------------------------------------
    /// List the git worktrees rein tracks: ones it made for subagents and ones
    /// threads and their subagents worked in.
    ///
    /// Answered with [`crate::ResponseBody::Worktrees`].
    ListWorktrees,
    /// Remove tracked worktrees from disk.
    ///
    /// Active worktrees are never removed. Without `force`, worktrees with
    /// uncommitted changes or unmerged owned branches are skipped. Deletes from
    /// disk, so it needs the `admin` scope.
    ClearWorktrees {
        /// Worktree paths to clear; `None` clears every non-active entry
        /// except thread workspaces, which are only removed when named.
        #[serde(default)]
        paths: Option<Vec<String>>,
        /// Remove even with uncommitted changes or unmerged commits.
        #[serde(default)]
        force: bool,
        /// Clear all: apply the same exclusions as `paths: None` — never a
        /// thread workspace — to the given paths.
        #[serde(default)]
        bulk: bool,
        /// The [`crate::TrackedWorktree::identity`] each path was shown with.
        /// A path that another checkout has by now is skipped. With `force`, so
        /// is one that is not named here.
        #[serde(default, skip_serializing_if = "std::collections::BTreeMap::is_empty")]
        #[ts(optional, as = "Option<std::collections::BTreeMap<String, String>>")]
        seen: std::collections::BTreeMap<String, String>,
    },
    /// This machine's settings for new thread worktrees.
    ///
    /// Answered with [`crate::ResponseBody::WorktreeSettings`].
    GetWorktreeSettings,
    /// Change where new thread worktrees go and how their branches are named.
    ///
    /// Answered with the saved [`crate::ResponseBody::WorktreeSettings`].
    SetWorktreeSettings {
        /// New settings for this machine.
        settings: crate::WorktreeSettings,
    },
    /// What the automatic worktree cleanup removed and kept (ADR-267).
    ///
    /// Only for a daemon whose [`crate::WorktreeSettings`] carries `cleanup`.
    /// Answered with [`crate::ResponseBody::WorktreeCleanup`].
    GetWorktreeCleanup,
    // ------------------------------------------------------------------
    // Text generation: thread titles written by a model.
    // ------------------------------------------------------------------
    /// List the configured text generators.
    ///
    /// Keys are never included; each row only reports whether one is stored.
    ListTextGenerators,
    /// Add a text generator. Its key goes into the daemon secret store and
    /// needs the `admin` scope.
    AddTextGenerator {
        /// Generator to add.
        generator: crate::text_generation::TextGeneratorDraft,
    },
    /// Change a text generator. A replacement key needs the `admin` scope.
    UpdateTextGenerator {
        /// Generator to change.
        generator_id: crate::text_generation::TextGeneratorId,
        /// Fields to change.
        patch: crate::text_generation::TextGeneratorPatch,
    },
    /// Remove a text generator and its stored key.
    RemoveTextGenerator {
        /// Generator to remove.
        generator_id: crate::text_generation::TextGeneratorId,
    },
    /// Send a tiny prompt through one generator and return the honest result.
    TestTextGenerator {
        /// Generator to test.
        generator_id: crate::text_generation::TextGeneratorId,
        /// Model to test; `None` uses the generator's stored model.
        #[serde(default)]
        model: Option<String>,
    },
    /// Read which model writes thread titles.
    GetTextGenerationSettings,
    /// Replace the title model. Needs the `admin` scope.
    ///
    /// A client that predates the Commit & PR mode omits `source_control`; the
    /// daemon then keeps the mode already configured instead of resetting it.
    SetTextGenerationSettings {
        /// New settings.
        settings: crate::text_generation::TextGenerationSettingsUpdate,
    },
    /// Read which text generator transcribes dictation on this host.
    GetDictationSettings,
    /// Pick the text generator and model that transcribe dictation. Needs
    /// the `admin` scope.
    SetDictationSettings {
        /// New settings.
        settings: crate::text_generation::DictationSettings,
    },
    /// Generate text from one supplied record, without loading a workspace or thread.
    EnhancePrompt {
        /// Use the PR guide instructions instead of the prompt editor.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        review_guide: Option<bool>,
        /// The text in the composer or a bounded pull request record.
        prompt: String,
        /// Editable rewrite instructions, separate from the unsent draft.
        instructions: String,
        /// The selected coding agent, unless a generator is explicitly chosen.
        harness: HarnessKind,
        /// Model selected in the composer or pinned in Chat settings.
        model: String,
        /// Explicit text generator in place of the coding agent.
        #[serde(default)]
        generator_id: Option<crate::text_generation::TextGeneratorId>,
    },
    /// Transcribe one recording with the host's dictation settings.
    ///
    /// The client uploads the audio first ([`Self::BeginUpload`]); the daemon
    /// sends it to the configured endpoint with the key it stores, answers
    /// [`crate::ResponseBody::Transcription`], and deletes the recording
    /// unless something else already uses the same bytes.
    TranscribeAudio {
        /// Never forward this recording to a generator, even after a settings change.
        #[serde(default)]
        #[ts(as = "Option<bool>", optional)]
        local_only: bool,
        /// The host dictation choice when recording began.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        speech_epoch: Option<String>,
        /// Content address of the uploaded recording.
        blob: AttachmentId,
        /// Folder it was dictated for: its project's preferred spellings go
        /// along as words to expect (ADR-282). An older daemon ignores it.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        path: Option<String>,
    },
    /// Delete an uploaded recording the person threw away before it was
    /// transcribed, so the host never keeps audio nobody asked it to read.
    ///
    /// Only an audio blob that nothing else uses goes; answers
    /// [`crate::ResponseBody::Ack`] whether or not one did.
    DiscardRecording {
        /// Content address of the uploaded recording.
        blob: AttachmentId,
    },
    /// Rename a thread. A generated title never replaces this name.
    RenameThread {
        /// Thread to rename.
        thread_id: ThreadId,
        /// New title, trimmed; empty is refused.
        title: String,
    },
    /// Write a new title for a thread with the title model (ADR-112).
    ///
    /// Answers once the model has answered, with the renamed thread. While it
    /// runs the summary says `title_generating`. A rename that lands
    /// meanwhile wins: the generated title is then dropped. Refused while the
    /// title model is Off or cannot title this thread's harness.
    RegenerateThreadTitle {
        /// Thread to retitle.
        thread_id: ThreadId,
    },
    /// List matching projects on trusted peers (ADR-176).
    ThreadMoveOptions {
        /// Conversation to move.
        thread_id: ThreadId,
    },
    /// Move after the current turn, or immediately when idle.
    MoveThreadToComputer {
        /// Conversation to move.
        thread_id: ThreadId,
        /// Account machine id.
        computer: HostId,
        /// Registered project there.
        project_id: String,
    },
    /// Keep a pending conversation here.
    CancelThreadMove {
        /// Conversation to keep.
        thread_id: ThreadId,
        /// Attempt shown to the caller.
        move_id: String,
    },
    /// Enable or disable sending and receiving on this computer.
    SetThreadMovesEnabled {
        /// Whether to allow new moves.
        enabled: bool,
    },
    /// Move a thread to another project on the same host (ADR-112).
    ///
    /// The conversation moves; files stay where they are. The next turn starts
    /// a fresh session in the project's folder with a handoff of the
    /// conversation. Refused while a turn runs, a message is queued or an
    /// approval waits.
    MoveThreadToProject {
        /// Thread to move.
        thread_id: ThreadId,
        /// Folder of a project registered on the thread's host.
        project_path: String,
    },
    /// Turn a chat into a project, in place (ADR-112).
    ///
    /// The chat's own folder is registered as a project and the thread stops
    /// being a chat. Nothing moves on disk and the session keeps running.
    TurnChatIntoProject {
        /// The chat thread.
        thread_id: ThreadId,
    },
    /// Ask a side question about a thread (ADR-112).
    ///
    /// Forks the thread at `turn_id` into a side chat nested under it, then
    /// sends `question` there. The parent is never changed and may keep
    /// working meanwhile.
    StartSideChat {
        /// One id per side question, reused when its answer is lost.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        start_id: Option<String>,
        /// The parent thread.
        thread_id: ThreadId,
        /// The turn the side chat sees through. Omitted, the daemon picks the
        /// parent's latest finished turn, so a client that has not loaded the
        /// transcript can still ask.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        turn_id: Option<crate::ids::TurnId>,
        /// The question, sent as the side chat's first message.
        question: String,
    },
    // ------------------------------------------------------------------
    // Projects: sidebar folders that exist before their first thread.
    // ------------------------------------------------------------------
    /// List the registered projects on a host.
    ListProjects {
        /// Host to list.
        host: HostId,
    },
    /// Add a project from an existing folder, a new folder or a clone.
    ///
    /// Adding a folder that is already registered returns that project.
    AddProject {
        /// Host that owns the folder.
        host: HostId,
        /// Where the project comes from.
        source: crate::projects::ProjectSource,
        /// Display name; defaults to the folder name.
        #[serde(default)]
        name: Option<String>,
    },
    /// Rename a project. The folder is not touched.
    RenameProject {
        /// Host that owns the project.
        host: HostId,
        /// Project to rename.
        project_id: String,
        /// New display name.
        name: String,
    },
    /// Remove a project from the sidebar. Its folder and threads are kept.
    RemoveProject {
        /// Host that owns the project.
        host: HostId,
        /// Project to remove.
        project_id: String,
    },
    /// Rename this computer on every device (ADR-141). `None`, or a name that
    /// is only white space, gives it its host name again. The daemon keeps
    /// the name, tells every connected client at once in `HostsChanged`, and
    /// copies it to rein-connect. Answered with `ComputerName`. A daemon that
    /// predates it reports no `computer_name` in its `hello`; a client checks
    /// that before asking.
    ///
    /// Needs `approve` to reach the daemon, and then `admin` or a grant
    /// rein-connect holds through the account (ADR-141): the rule
    /// rein-connect's own rename route follows.
    SetComputerName {
        /// The new name, under [`crate::normalize_computer_name`]'s rules.
        #[serde(default)]
        name: Option<String>,
    },
    /// List the folders inside one directory, for picking a project location.
    BrowseDirectories {
        /// Host to browse.
        host: HostId,
        /// Directory to list; `None` or `~` lists the home directory.
        #[serde(default)]
        path: Option<String>,
    },
    /// Clone a repository in the background and register it as a project.
    ///
    /// Answers at once with the clone's starting state; progress arrives as
    /// [`crate::ServerFrame::ProjectCloneEvent`] frames and the last frame
    /// carries the project or the error. A folder that already holds the same
    /// repository is opened instead of cloned.
    StartProjectClone {
        /// Host that clones.
        host: HostId,
        /// Clone URL, or `owner/repo` for GitHub.
        url: String,
        /// Existing folder to clone into; `None` uses the rein-managed root
        /// (see [`Self::GetProjectSettings`]), created when missing.
        #[serde(default)]
        parent: Option<String>,
        /// Folder name; defaults to the repository name.
        #[serde(default)]
        folder: Option<String>,
        /// Display name; defaults to the folder name.
        #[serde(default)]
        name: Option<String>,
        /// A random id the client makes for this one start, so it can find
        /// its own clone if the reply is lost: the daemon stores it with the
        /// clone and echoes it in [`crate::projects::ProjectClone::submission_id`].
        /// At most 128 characters. Older clients send none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        submission_id: Option<String>,
    },
    /// Stop a running clone and remove its partial folder.
    CancelProjectClone {
        /// Host that runs the clone.
        host: HostId,
        /// Clone to stop.
        clone_id: String,
    },
    /// The clones running now, plus ones that ended in the last minutes.
    ListProjectClones {
        /// Host to ask.
        host: HostId,
    },
    /// Read where cloned repositories go on a host.
    GetProjectSettings {
        /// Host to ask.
        host: HostId,
    },
    /// Change where cloned repositories go on a host.
    SetProjectSettings {
        /// Host to change.
        host: HostId,
        /// New root folder (`~` expands); `None` goes back to `~/rein`.
        #[serde(default)]
        managed_root: Option<String>,
    },
    // ------------------------------------------------------------------
    // Guest links: one thread, one browser, no account (ADR-044).
    // ------------------------------------------------------------------
    /// Read whether guest links are on and this thread already has a link.
    GetGuestSharing {
        /// Thread to report.
        thread_id: ThreadId,
    },
    /// Create a link for one thread, ending any earlier one.
    ShareThreadWithGuest {
        /// Thread to share.
        thread_id: ThreadId,
    },
    /// End the thread's link and delete the files of its waiting messages.
    StopGuestSharing {
        /// Thread to stop sharing.
        thread_id: ThreadId,
    },
    /// Run one waiting guest message as a normal turn.
    SendGuestRequest {
        /// Thread the request belongs to.
        thread_id: ThreadId,
        /// Request to send.
        request_id: String,
    },
    /// Discard one waiting guest message and its files.
    DismissGuestRequest {
        /// Thread the request belongs to.
        thread_id: ThreadId,
        /// Request to dismiss.
        request_id: String,
    },
    /// Read the machine-wide guest-links setting.
    GetGuestSettings,
    /// Turn guest links on or off for this machine.
    SetGuestSettings {
        /// New setting. Turning it off disables every live link at once.
        enabled: bool,
    },
    /// Read this machine's phone-alert publishing switch.
    GetAgentAlertSettings,
    /// Turn publishing of agent alerts to a phone on or off.
    SetAgentAlertSettings {
        /// New setting. Off stops every publish immediately.
        enabled: bool,
    },
    /// Find conversations that Claude Code and Codex already saved on a host.
    ///
    /// Discovery is read-only; nothing is imported until
    /// [`Self::ImportSessions`] names a project.
    ScanSessionImports {
        /// Host to scan.
        host: HostId,
    },
    /// Import every not-yet-imported conversation in the named projects.
    ///
    /// The daemon scans again so a conversation written since the scan is
    /// picked up, registers projects it does not have, and creates one thread
    /// per conversation. It answers as soon as the run starts; progress
    /// arrives as [`crate::ImportEvent`] frames.
    ImportSessions {
        /// Host to import on.
        host: HostId,
        /// `ImportProject::key` values the person checked.
        #[serde(default)]
        projects: Vec<String>,
        /// A random id the client makes for this one start, so it can find
        /// its own run if the reply is lost: the daemon stores it with the run
        /// and echoes it in [`crate::import::ImportProgress::submission_id`].
        /// At most 128 characters. Older clients send none.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        submission_id: Option<String>,
    },
    /// The current or most recent import run, so a client that reconnects can
    /// show its progress.
    SessionImportStatus {
        /// Host to ask.
        host: HostId,
    },
    // ------------------------------------------------------------------
    // Project config: `rein.json` actions, approval and overrides (ADR-147).
    // A daemon that answers these reports `hello.project_config`.
    // ------------------------------------------------------------------
    /// Read a folder's `rein.json`, whether it is approved here, and the
    /// settings a new worktree of it uses.
    ///
    /// `path` is a registered project or a thread's workspace. Answered with
    /// [`crate::ResponseBody::ProjectConfig`].
    GetProjectConfig {
        /// Host that owns the folder.
        host: HostId,
        /// Absolute folder path.
        path: String,
    },
    /// Approve the folder's `rein.json` as it is now, or withdraw approval.
    ///
    /// `hash` must name the file's current content (the one the person was
    /// shown); a file that changed since is refused with `conflict`. `None`
    /// withdraws approval. Answered with [`crate::ResponseBody::ProjectConfig`].
    SetProjectConfigTrust {
        /// Host that owns the folder.
        host: HostId,
        /// Absolute folder path.
        path: String,
        /// The SHA-256 the person approved; `None` withdraws approval.
        #[serde(default)]
        hash: Option<String>,
        /// The person was also shown the file's `worktree.create` and
        /// `worktree.remove`, and approved them (ADR-280). An app that does
        /// not know them leaves this out, and they do not run.
        #[serde(default, skip_serializing_if = "std::ops::Not::not")]
        #[ts(optional, as = "Option<bool>")]
        worktree_commands: bool,
    },
    /// Replace the project's overrides on this computer.
    ///
    /// Answered with [`crate::ResponseBody::ProjectConfig`].
    SetProjectConfigOverrides {
        /// Host that owns the folder.
        host: HostId,
        /// Absolute folder path.
        path: String,
        /// The new overrides; `None` fields inherit.
        overrides: crate::ProjectConfigOverrides,
        /// With hello.project_override_fields, only change these keys. Omitted values inherit.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        fields: Option<Vec<String>>,
        /// Compare just the selected fields with what the editor read.
        #[serde(default, skip_serializing_if = "Option::is_none")]
        #[ts(optional)]
        expected_overrides: Option<crate::ProjectConfigOverrides>,
    },
    /// This computer's settings for every project's `rein.json` settings.
    ///
    /// Answered with [`crate::ResponseBody::ProjectConfigDefaults`].
    GetProjectConfigDefaults {
        /// Host to ask.
        host: HostId,
    },
    /// Replace this computer's settings.
    ///
    /// Answered with [`crate::ResponseBody::ProjectConfigDefaults`].
    SetProjectConfigDefaults {
        /// Host to change.
        host: HostId,
        /// The new settings; `None` fields inherit from the file.
        defaults: crate::ProjectConfigDefaults,
    },
    /// Run one action from the folder's approved `rein.json` in a new
    /// terminal.
    ///
    /// `hash` is the content the person saw; the daemon refuses a file that
    /// changed since or is not approved. Answered with
    /// [`crate::ResponseBody::ProjectActionRun`]; the client attaches to its
    /// terminal.
    RunProjectAction {
        /// Host that owns the folder.
        host: HostId,
        /// Absolute folder path: the thread's workspace.
        path: String,
        /// The thread the terminal belongs to.
        #[serde(default)]
        thread_id: Option<ThreadId>,
        /// The action's name.
        action: String,
        /// The file content the person saw.
        hash: String,
        /// Initial terminal columns.
        cols: u16,
        /// Initial terminal rows.
        rows: u16,
    },
    /// Recent action runs, for a client that reconnects.
    ///
    /// Answered with [`crate::ResponseBody::ProjectActionRuns`].
    ListProjectActionRuns {
        /// Host to ask.
        host: HostId,
        /// Only this thread's runs.
        #[serde(default)]
        thread_id: Option<ThreadId>,
    },
    /// Dev servers a thread started, and the preview tunnel to them
    /// (ADR-158). Only a daemon whose `hello` reports `local_servers`
    /// understands it.
    LocalServers {
        /// The operation.
        request: crate::local_servers::LocalServersRequest,
    },
    /// Agents using the built-in browser (ADR-148). Only a daemon whose
    /// `hello` reports `browser_agent` understands it.
    Browser {
        /// The operation.
        request: crate::browser::BrowserRequest,
    },
    /// The browser on the computer itself (ADR-283). Only a daemon whose
    /// `hello` reports `server_browser` understands it.
    ServerBrowser {
        /// The operation.
        request: crate::server_browser::ServerBrowserRequest,
    },
    /// This app's theme and sidebar, for agents to read and change. Only a
    /// daemon whose `hello` reports `app_appearance` understands it.
    AppAppearance {
        /// The operation.
        request: crate::app_appearance::AppAppearanceRequest,
    },
    /// Simulators, emulators and Android phones beside a thread (ADR-153).
    /// Only a daemon whose `hello` reports `devices` understands it.
    Devices {
        /// The operation.
        request: crate::devices::DevicesRequest,
    },
    /// Widgets agents made for the phone's home screen (ADR-276). Only a
    /// daemon whose `hello` reports `home_widgets` understands it.
    HomeWidgets {
        /// The operation.
        request: crate::home_widgets::HomeWidgetsRequest,
    },
    /// Speech models the computer downloads and runs itself. Only a daemon
    /// whose `hello` reports `local_speech` understands it.
    LocalSpeech {
        /// The operation.
        request: crate::local_speech::LocalSpeechRequest,
    },
    /// A project's other repositories and folders (ADR-278). Only a daemon
    /// whose `hello` reports `project_folders` understands it.
    ProjectFolders {
        /// The operation.
        request: crate::project_folders::ProjectFoldersRequest,
    },
    /// A project's preferred spellings and the transcript cleanup model
    /// (ADR-282). Only a daemon whose `hello` reports `voice_words`
    /// understands it.
    VoiceWords {
        /// The operation.
        request: crate::voice_words::VoiceWordsRequest,
    },
    /// Sets this computer's colour (ADR-150), or clears it with `None`.
    ///
    /// Answered with [`crate::ResponseBody::MachineAppearance`]; every
    /// connected client also hears [`crate::ServerFrame::MachineAppearance`].
    /// Only a daemon whose hello says `machine_appearance` understands it.
    SetMachineAppearance {
        /// The new look.
        appearance: crate::MachineAppearance,
    },
    /// Whether this computer can read `op://` references (ADR-151).
    ///
    /// Answered with [`crate::ResponseBody::SecretsStatus`]. Only a daemon
    /// whose hello says `secrets` understands it.
    GetSecretsStatus,
    /// Reads one `op://` reference now and says whether it worked, without
    /// returning the value (ADR-151).
    ///
    /// Answered with [`crate::ResponseBody::SecretReferenceChecked`].
    CheckSecretReference {
        /// The reference, such as `op://vault/item/field`.
        reference: String,
    },
    /// Answers a secret card an agent opened (ADR-151).
    ///
    /// The values go to an owner-only file for the agent and nowhere else:
    /// not the journal, not a log, not another device. Answered with
    /// [`crate::ResponseBody::Ok`]; every client hears
    /// [`crate::Event::SecretRequestResolved`].
    AnswerSecretRequest {
        /// Thread the card is in.
        thread_id: ThreadId,
        /// The card's [`crate::SecretRequest::request_id`].
        request_id: String,
        /// Save the values, or decline.
        answer: crate::SecretAnswer,
    },
    /// Asks whether the daemon is there, answered with
    /// [`crate::ResponseBody::Ack`] (ADR-204).
    ///
    /// The daemon answers it from the connection's read loop, ahead of
    /// whatever request is running, so a slow request never makes a live
    /// link look dead. Sent only to a daemon whose hello reports `ping`.
    Ping,
    /// Runs `request` at most once for `action_id` (ADR-210).
    ///
    /// A client whose connection dropped after it wrote an action cannot tell
    /// whether the action arrived, so it sends the same action again, wrapped
    /// with the same id, on its next socket. The daemon runs the first copy
    /// that arrives and answers every later copy with that copy's answer
    /// without running it again: a resend never undoes a change another
    /// device made in between. Only a thread action, a Stop or an approval
    /// answer may be wrapped; anything else, a nested `once`, or the same id
    /// with another request is refused as `invalid_request`. Sent only to a
    /// daemon whose hello reports `idempotent_actions`.
    Once {
        /// Client-chosen id, the same on every copy of one action.
        action_id: String,
        /// The action.
        request: Box<ClientRequest>,
    },
}

impl ClientRequest {
    /// The scope a paired device must hold to send this request.
    ///
    /// The match is exhaustive on purpose: a new variant will not compile until
    /// it is classified. Reads of thread state and settings need only `view`.
    pub fn required_scope(&self) -> crate::connect::PairScope {
        use crate::connect::PairScope::{Admin, Approve, Files, Terminal, View};
        match self {
            Self::Hello { .. }
            | Self::Ping
            | Self::ListHosts
            | Self::ListThreads { .. }
            | Self::SearchThreads { .. }
            | Self::GetThread { .. }
            | Self::Subscribe { .. }
            | Self::WatchThreads { .. }
            | Self::GetBlob { .. }
            | Self::ResolveMessageImage { .. }
            | Self::McpList
            | Self::SkillsList { .. }
            | Self::SkillsConflicts { .. }
            | Self::SkillsDiff { .. }
            | Self::ListProxyProfiles
            | Self::ListProxyModels { .. }
            | Self::ListProxyLimits { .. }
            | Self::UsageQuery { .. }
            | Self::GetUsage { .. }
            | Self::GetLimits
            | Self::GetAccountLimits { .. }
            | Self::GetAccountLimitsSettings
            | Self::GetUsagePrices
            | Self::ListResets
            | Self::ListFailoverOptions { .. }
            | Self::ListHarnessVersions
            | Self::GetHarnessSetup
            | Self::ListHarnessModels { .. }
            | Self::ListAcpAgents
            | Self::ListProviderCatalog
            | Self::GetThreadQueue { .. }
            | Self::ListWorktrees
            | Self::GetWorktreeSettings
            | Self::GetWorktreeCleanup
            | Self::RewindPlan { .. }
            | Self::GetRewindSettings
            | Self::GetCompactionSettings
            | Self::GetGitSettings
            | Self::ForgeListAccounts
            | Self::ForgeDetectRepo { .. }
            | Self::ForgeListPrs { .. }
            | Self::ForgeRepoInfo { .. }
            | Self::ForgeGetPr { .. }
            | Self::ForgeGetPrDiff { .. }
            | Self::ForgeListPrComments { .. }
            | Self::ForgeListChecks { .. }
            | Self::ForgeListPrCommits { .. }
            | Self::ForgeGetPrLifecycle { .. }
            | Self::ForgeGetPrReviewTools { .. }
            | Self::ForgeListPrChoices { .. }
            | Self::ForgeListPrArtifacts { .. }
            | Self::ForgeOpenPrArtifact { .. }
            | Self::ForgeReadPrArtifact { .. }
            | Self::ForgeGetPrStack { .. }
            | Self::ForgePrActions { .. }
            | Self::ListThreadPullRequests { .. }
            | Self::ListPrThreads { .. }
            | Self::ForgeListIssues { .. }
            | Self::ForgeGetIssue { .. }
            | Self::ForgeListIssueComments { .. }
            | Self::LinearListAccounts
            | Self::LinearListTeams { .. }
            | Self::LinearProjectTeams
            | Self::LinearListIssues { .. }
            | Self::ListIssueFilters
            | Self::LinearGetIssue { .. }
            | Self::JiraListAccounts
            | Self::JiraListProjects { .. }
            | Self::JiraProjectBindings
            | Self::JiraListIssueTypes { .. }
            | Self::JiraListIssues { .. }
            | Self::JiraGetIssue { .. }
            | Self::ListThreadIssues { .. }
            | Self::ListProjects { .. }
            | Self::ListProjectClones { .. }
            | Self::GetProjectSettings { .. }
            | Self::GetMachineCapacity
            | Self::ScanSessionImports { .. }
            | Self::SessionImportStatus { .. }
            | Self::GetProjectConfig { .. }
            | Self::GetProjectConfigDefaults { .. }
            | Self::ListProjectActionRuns { .. }
            | Self::GetNetworkAccess
            | Self::GetRelayStatus
            | Self::ListDirectDevices
            | Self::ListTextGenerators
            | Self::GetTextGenerationSettings
            | Self::GetDictationSettings
            | Self::GetGuestSharing { .. }
            | Self::GetGuestSettings
            | Self::GetAgentAlertSettings
            | Self::GetThreadLifecycleSettings
            | Self::GetJournalSpace
            | Self::ListSchedules
            | Self::ListScheduleRuns { .. }
            | Self::GitStatus { .. }
            // Every client holds `view`; the daemon's handler is the real
            // check (`admin` or an app of the account, ADR-141), so `admin`
            // alone works without `approve`.
            | Self::SetComputerName { .. } => View,
            Self::CreateThread { .. }
            | Self::ForkThread { .. }
            | Self::SendMessage { .. }
            | Self::CompactThread { .. }
            | Self::RewindThread { .. }
            | Self::QueueMessage { .. }
            | Self::Interrupt { .. }
            | Self::ForceStopAgent { .. }
            | Self::RespondApproval { .. }
            | Self::BeginUpload { .. }
            | Self::CommitUpload { .. }
            | Self::AbortUpload { .. }
            | Self::QueryUpload { .. }
            | Self::SetThreadTab { .. }
            | Self::SettleThread { .. }
            | Self::UnsettleThread { .. }
            | Self::PinThread { .. }
            | Self::UnpinThread { .. }
            | Self::ReorderPinnedThread { .. }
            | Self::ReorderActiveThread { .. }
            | Self::SetThreadAutoSettle { .. }
            | Self::ContinueThread { .. }
            | Self::AnswerInterruptedQuestion { .. }
            | Self::SetThreadContinueAfterRestart { .. }
            | Self::VisitThread { .. }
            | Self::ArchiveThread { .. }
            | Self::UnarchiveThread { .. }
            | Self::MarkThreadUnread { .. }
            | Self::SetThreadRuntimeMode { .. }
            | Self::SetThreadModel { .. }
            | Self::SetThreadReasoningEffort { .. }
            | Self::SetThreadFast { .. }
            | Self::SwitchThreadHarness { .. }
            | Self::Snooze { .. }
            | Self::CancelResume { .. }
            | Self::ResumeNow { .. }
            | Self::FailOver { .. }
            | Self::GitCommit { .. }
            | Self::GitPush { .. }
            | Self::GitFetch { .. }
            | Self::GitPull { .. }
            | Self::GitCreateBranch { .. }
            | Self::RestoreWorktree { .. }
            | Self::GenerateGitCommitMessage { .. }
            | Self::GeneratePullRequestText { .. }
            | Self::EnhancePrompt { .. }
            | Self::TranscribeAudio { .. }
            | Self::DiscardRecording { .. }
            | Self::ForgeRerunChecks { .. }
            | Self::ForgeApplyPrLifecycle { .. }
            | Self::ForgeWritePr { .. }
            | Self::ForgeRestackPrs { .. }
            | Self::ForgeMergePrStack { .. }
            | Self::ForgeReply { .. }
            | Self::ForgeComment { .. }
            | Self::ForgeActOnPr { .. }
            | Self::StartOnPullRequest { .. }
            | Self::ForgeOpenPr { .. }
            | Self::ForgeHandPrToAgent { .. }
            | Self::LinkPullRequest { .. }
            | Self::UnlinkPullRequest { .. }
            | Self::WatchPullRequest { .. }
            | Self::UnwatchPullRequest { .. }
            | Self::ForgeCommentIssue { .. }
            | Self::ForgeUpdateIssue { .. }
            | Self::ForgeCreateIssue { .. }
            | Self::LinearCreateIssue { .. }
            | Self::SaveIssueFilter { .. }
            | Self::DeleteIssueFilter { .. }
            | Self::LinearCommentIssue { .. }
            | Self::LinearSetProjectTeam { .. }
            | Self::JiraSetProjectBinding { .. }
            | Self::JiraCreateIssue { .. }
            | Self::JiraUpdateIssue { .. }
            | Self::JiraTransitionIssue { .. }
            | Self::JiraCommentIssue { .. }
            | Self::LinkIssue { .. }
            | Self::UnlinkIssue { .. }
            | Self::RenameThread { .. }
            | Self::SetThreadGroup { .. }
            | Self::RenameThreadGroup { .. }
            | Self::UngroupThreads { .. }
            | Self::PinGroupMember { .. }
            | Self::RegenerateThreadTitle { .. }
            | Self::MoveThreadToProject { .. }
            | Self::ThreadMoveOptions { .. }
            | Self::MoveThreadToComputer { .. }
            | Self::CancelThreadMove { .. }
            | Self::SetThreadMovesEnabled { .. }
            | Self::StartSideChat { .. }
            | Self::RenameProject { .. }
            | Self::RemoveProject { .. }
            | Self::SendGuestRequest { .. }
            | Self::DismissGuestRequest { .. }
            | Self::ImportSessions { .. }
            | Self::ListHarnessCommands { .. }
            | Self::ThreadGoal { .. } => Approve,
            Self::TerminalOpen { .. }
            | Self::TerminalAttach { .. }
            | Self::TerminalList { .. }
            | Self::TerminalShells { .. }
            | Self::TerminalResize { .. }
            | Self::TerminalAck { .. }
            | Self::TerminalClose { .. }
            | Self::TerminalDetach { .. }
            | Self::RunProjectAction { .. }
            | Self::SetUpWorktree { .. } => Terminal,
            Self::FsList { .. }
            | Self::FsRead { .. }
            | Self::FsFindFiles { .. }
            | Self::FsDownload { .. }
            | Self::FsWrite { .. }
            | Self::FsCreate { .. }
            | Self::FsRename { .. }
            | Self::FsDelete { .. }
            | Self::FsRestore { .. }
            | Self::FsSearch { .. }
            | Self::FsWatch { .. }
            | Self::FsSearchCancel { .. }
            | Self::FsUnwatch { .. }
            | Self::FsDiff { .. }
            | Self::FsTurnChanges { .. }
            | Self::FsDiffFiles { .. }
            | Self::FsDiffCommits { .. }
            | Self::FsBranches { .. }
            | Self::AddProject { .. }
            | Self::TurnChatIntoProject { .. }
            | Self::StartProjectClone { .. }
            | Self::CancelProjectClone { .. }
            | Self::BrowseDirectories { .. } => Files,
            Self::McpUpsert { .. }
            | Self::McpRemove { .. }
            | Self::SkillsAdd { .. }
            | Self::SkillsUpdate { .. }
            | Self::SkillsRemove { .. }
            | Self::SkillsSetEnabled { .. }
            | Self::SkillsImportPreview { .. }
            | Self::SkillsImportCommit { .. }
            | Self::SkillsResolveConflict { .. }
            | Self::SkillsSyncNow
            | Self::SkillsManagedPreview { .. }
            | Self::SkillsSetManaged { .. }
            | Self::SkillsSetManagedLabs { .. }
            | Self::SkillsDisabledAction { .. }
            | Self::SkillsSetOn { .. }
            | Self::SkillsResolveDuplicate { .. }
            | Self::SkillsListPackage { .. }
            | Self::SkillsAddPackage { .. }
            | Self::AddProxyProfile { .. }
            | Self::UpdateProxyProfile { .. }
            | Self::RemoveProxyProfile { .. }
            | Self::TestProxyProfile { .. }
            | Self::SetProxyHarnessOverride { .. }
            | Self::ApplyProxyOverrides { .. }
            | Self::PickProxyFailover { .. }
            | Self::SetAutoResumePolicy { .. }
            | Self::GetAcpAgent { .. }
            | Self::AddAcpAgent { .. }
            | Self::UpdateAcpAgent { .. }
            | Self::RemoveAcpAgent { .. }
            | Self::ProbeAcpAgent { .. }
            | Self::ListAcpRegistry { .. }
            | Self::PlanAcpRegistryInstall { .. }
            | Self::InstallAcpRegistryAgent { .. }
            | Self::ForgeAddAccount { .. }
            | Self::ForgeRemoveAccount { .. }
            | Self::ForgeDeviceFlowStart { .. }
            | Self::ForgeDeviceFlowPoll { .. }
            | Self::LinearConnect { .. }
            | Self::LinearRemoveAccount { .. }
            | Self::JiraConnect { .. }
            | Self::JiraRemoveAccount { .. }
            | Self::PairingConfirmations
            | Self::ConfirmPairing { .. }
            | Self::SetNetworkAccess { .. }
            | Self::StartConnectSignIn { .. }
            | Self::CancelConnectSignIn
            | Self::CreateDirectPairing { .. }
            | Self::CancelDirectPairing
            | Self::RevokeDirectDevice { .. }
            | Self::ForgeImportCli { .. }
            | Self::UpdateHarness { .. }
            | Self::InstallHarness { .. }
            | Self::SignInHarness { .. }
            | Self::SubmitHarnessSignInCode { .. }
            | Self::CancelHarnessSetup { .. }
            | Self::PrepareHostUpdate { .. }
            | Self::CommitHostUpdate { .. }
            | Self::CancelHostUpdate { .. }
            | Self::HoldInstallsForRestart { .. }
            | Self::ReleaseInstallHold { .. }
            | Self::ClearWorktrees { .. }
            | Self::SetWorktreeSettings { .. }
            | Self::SetRewindSettingsEnabled { .. }
            | Self::SetCompactionCheckpoints { .. }
            | Self::SetGitForkPrsEnabled { .. }
            | Self::SetAccountLimitsSettings { .. }
            | Self::SetUsagePrices { .. }
            | Self::SetHiddenUsageModels { .. }
            | Self::SetUsageModelMerges { .. }
            | Self::AddTextGenerator { .. }
            | Self::UpdateTextGenerator { .. }
            | Self::RemoveTextGenerator { .. }
            | Self::TestTextGenerator { .. }
            | Self::SetTextGenerationSettings { .. }
            | Self::SetDictationSettings { .. }
            | Self::ShareThreadWithGuest { .. }
            | Self::StopGuestSharing { .. }
            | Self::SetGuestSettings { .. }
            | Self::SetAgentAlertSettings { .. }
            | Self::SetThreadLifecycleSettings { .. }
            | Self::ReclaimJournalSpace
            | Self::SetThreadGroupsEnabled { .. }
            | Self::SetProjectSettings { .. }
            | Self::SetProjectConfigTrust { .. }
            | Self::SetProjectConfigOverrides { .. }
            | Self::SetProjectConfigDefaults { .. }
            | Self::CreateSchedule { .. }
            | Self::UpdateSchedule { .. }
            | Self::DeleteSchedule { .. }
            | Self::SetScheduleEnabled { .. }
            | Self::RunScheduleNow { .. }
            | Self::RotateScheduleWebhook { .. }
            | Self::GetScheduleWebhookUrl { .. }
            | Self::ListDamagedThreads
            | Self::ExportDamagedThread {..}
            | Self::RetryDamagedThread {..}
            | Self::SetMachineAppearance { .. } => Admin,
            // Whether `op` is there is a view, like the rest of Settings;
            // running it is the owner's. Giving an agent a value is the
            // same act as answering its approval.
            Self::GetSecretsStatus => View,
            Self::CheckSecretReference { .. } => Admin,
            Self::AnswerSecretRequest { .. } => Approve,
            Self::Mcp { request } => match request {
                crate::mcp::McpRequest::ListServers
                | crate::mcp::McpRequest::ListTools { .. }
                | crate::mcp::McpRequest::PendingApprovals
                // Showing the app a thread already rendered is part of
                // viewing the thread.
                | crate::mcp::McpRequest::ReadAppDocument { .. }
                | crate::mcp::McpRequest::GetAppTool { .. } => View,
                // An app's tool call or resource read acts for the thread and
                // reaches its server, like a message.
                crate::mcp::McpRequest::CallAppTool { .. }
                | crate::mcp::McpRequest::ReadAppResource { .. } => Approve,
                // Answering a remote call is the owner's approval, not an
                // administrative reconfiguration.
                crate::mcp::McpRequest::RespondApproval { .. } => Approve,
                _ => Admin,
            },
            Self::Memory { request } => request.required_scope(),
            // What it wraps decides (ADR-210).
            Self::Once { request, .. } => request.required_scope(),
            Self::Instructions { request } => request.required_scope(),
            Self::Vault { request } => request.required_scope(),
            Self::Workflow { request } => request.required_scope(),
            Self::LocalServers { request } => request.required_scope(),
            Self::HomeWidgets { request } => request.required_scope(),
            Self::LocalSpeech { request } => request.required_scope(),
            Self::ProjectFolders { request } => request.required_scope(),
            Self::VoiceWords { request } => request.required_scope(),
            Self::Browser { request } => request.required_scope(),
            Self::ServerBrowser { request } => request.required_scope(),
            Self::AppAppearance { request } => request.required_scope(),
            Self::Devices { request } => request.required_scope(),
            Self::Subagent { request } => match request {
                crate::subagents::SubagentRequest::ListSubagents { .. }
                | crate::subagents::SubagentRequest::GetSubagent { .. }
                | crate::subagents::SubagentRequest::GetNativeSubagentTranscript { .. } => View,
                _ => Approve,
            },
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::common::DeviceInfo;
    use crate::ids::DeviceId;

    #[test]
    fn an_older_clients_watch_asks_for_single_changes() {
        // ADR-209: only a client that asks gets `fs_changed_batch`.
        let older = serde_json::json!({
            "type": "fs_watch", "host": "host_a", "workspace": "/w", "paths": []
        });
        match serde_json::from_value::<ClientRequest>(older).unwrap() {
            ClientRequest::FsWatch { batch, .. } => assert!(!batch),
            other => panic!("unexpected request: {other:?}"),
        }
        let newer = serde_json::json!({
            "type": "fs_watch", "host": "host_a", "workspace": "/w", "paths": [], "batch": true
        });
        match serde_json::from_value::<ClientRequest>(newer).unwrap() {
            ClientRequest::FsWatch { batch, .. } => assert!(batch),
            other => panic!("unexpected request: {other:?}"),
        }
    }

    #[test]
    fn a_subscribe_that_can_reload_is_still_read_by_an_older_shape() {
        // An older client's subscribe has no `accepts_snapshot`: it is replayed.
        let older = serde_json::json!({"type": "subscribe", "topics": ["all"], "since_seq": 4});
        match serde_json::from_value::<ClientRequest>(older).unwrap() {
            ClientRequest::Subscribe {
                since_seq,
                accepts_snapshot,
                ..
            } => {
                assert_eq!(since_seq, Some(4));
                assert!(!accepts_snapshot);
            }
            other => panic!("unexpected request: {other:?}"),
        }
        let newer = ClientRequest::Subscribe {
            watch_damaged_threads: None,
            since_boot_id: None,
            topics: vec![crate::Topic::All],
            since_seq: Some(4),
            accepts_snapshot: true,
            thread_ids: None,
        };
        let value = serde_json::to_value(&newer).unwrap();
        assert_eq!(value["accepts_snapshot"], serde_json::json!(true));
        // A client that names no set writes exactly what an older one wrote.
        assert!(value.get("thread_ids").is_none());
        let following = ClientRequest::Subscribe {
            watch_damaged_threads: None,
            since_boot_id: None,
            topics: vec![crate::Topic::All],
            since_seq: Some(4),
            accepts_snapshot: true,
            thread_ids: Some(vec![crate::ThreadId::new("thr_a")]),
        };
        match serde_json::from_value::<ClientRequest>(serde_json::to_value(&following).unwrap())
            .unwrap()
        {
            ClientRequest::Subscribe { thread_ids, .. } => {
                assert_eq!(thread_ids, Some(vec![crate::ThreadId::new("thr_a")]));
            }
            other => panic!("unexpected request: {other:?}"),
        }
    }

    #[test]
    fn hello_serialises_with_an_internal_type_tag() {
        let frame = ClientFrame {
            id: 7,
            body: ClientRequest::Hello {
                protocol_version: crate::PROTOCOL_VERSION,
                device: DeviceInfo {
                    device_id: DeviceId::new("dev_1"),
                    name: "test".into(),
                    platform: "linux".into(),
                    app_version: "0.1.0".into(),
                },
            },
        };
        let value = serde_json::to_value(&frame).unwrap();
        assert_eq!(value["id"], 7);
        assert_eq!(value["body"]["type"], "hello");
        assert_eq!(value["body"]["protocol_version"], 1);
    }

    #[test]
    fn older_send_message_frames_are_ordinary_sends() {
        let frame: ClientFrame = serde_json::from_value(serde_json::json!({
            "id": 3,
            "body": {
                "type": "send_message",
                "thread_id": "th_1",
                "text": "hello",
                "attachments": []
            }
        }))
        .expect("an older frame still parses");
        match frame.body {
            ClientRequest::SendMessage {
                steer,
                turn_id,
                text,
                ..
            } => {
                assert!(!steer, "a frame without the flag queues");
                assert_eq!(turn_id, None, "an older frame names no turn");
                assert_eq!(text, "hello");
            }
            other => panic!("expected send_message, got {other:?}"),
        }
    }

    #[test]
    fn a_client_message_id_is_optional_and_round_trips() {
        let request: ClientRequest = serde_json::from_value(serde_json::json!({
            "type": "send_message",
            "thread_id": "th_1",
            "text": "hello",
            "attachments": [],
            "client_message_id": "0193b2c4-7d1e-7a00-8000-000000000001"
        }))
        .expect("a send with an id parses");
        let ClientRequest::SendMessage {
            client_message_id, ..
        } = &request
        else {
            panic!("expected send_message, got {request:?}");
        };
        assert_eq!(
            client_message_id.as_deref(),
            Some("0193b2c4-7d1e-7a00-8000-000000000001")
        );
        let back: ClientRequest =
            serde_json::from_value(serde_json::to_value(&request).unwrap()).unwrap();
        assert_eq!(back, request);
    }

    #[test]
    fn a_steer_names_the_turn_it_observed() {
        let request = ClientRequest::SendMessage {
            thread_id: ThreadId::new("th_1"),
            text: "go left".into(),
            attachments: Vec::new(),
            steer: true,
            turn_id: Some(TurnId::new("turn_1")),
            client_message_id: None,
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["type"], "send_message");
        assert_eq!(value["steer"], true);
        assert_eq!(value["turn_id"], "turn_1");
        assert!(
            value.get("client_message_id").is_none(),
            "a send without an id leaves the field out for older daemons"
        );
        let back: ClientRequest = serde_json::from_value(value).unwrap();
        assert_eq!(back, request);
    }

    #[test]
    fn queue_actions_round_trip() {
        let request = ClientRequest::QueueMessage {
            expected_revision: Some(1_802_345_678_123_456),
            thread_id: ThreadId::new("th_1"),
            message_id: crate::ids::QueuedMessageId::new("qm_1"),
            action: QueueAction::Edit {
                text: "edited".into(),
                attachments: Vec::new(),
            },
        };
        let value = serde_json::to_value(&request).unwrap();
        assert_eq!(value["type"], "queue_message");
        assert_eq!(value["action"]["type"], "edit");
        assert_eq!(value["action"]["text"], "edited");
        let back: ClientRequest = serde_json::from_value(value).unwrap();
        assert_eq!(back, request);
        assert_eq!(
            request.required_scope(),
            crate::connect::PairScope::Approve,
            "changing a queue is the owner's approval"
        );
        assert_eq!(
            ClientRequest::GetThreadQueue {
                thread_id: ThreadId::new("th_1"),
                offset: 0,
            }
            .required_scope(),
            crate::connect::PairScope::View,
            "reading the queue is a view, like the summary that counts it"
        );
    }

    #[test]
    fn required_scopes_follow_what_a_request_can_change() {
        use crate::connect::PairScope::{Admin, Approve, Files, Terminal, View};
        let repo = || crate::forge::ForgeRepoRef {
            forge: crate::forge::ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "o".into(),
            repo: "r".into(),
        };
        let thread = || ThreadId::new("th_1");
        let cases: Vec<(ClientRequest, crate::connect::PairScope)> = vec![
            (ClientRequest::ListHosts, View),
            (ClientRequest::Ping, View),
            // Reading what each agent needs is a view; installing software
            // and signing an agent in to an account are the owner's (ADR-116).
            (ClientRequest::GetHarnessSetup, View),
            // A computer's colour shows on every device, so it is the owner's.
            (
                ClientRequest::SetMachineAppearance {
                    appearance: crate::MachineAppearance::default(),
                },
                Admin,
            ),
            (ClientRequest::GetSecretsStatus, View),
            (
                ClientRequest::CheckSecretReference {
                    reference: "op://vault/item/field".into(),
                },
                Admin,
            ),
            (
                ClientRequest::AnswerSecretRequest {
                    thread_id: thread(),
                    request_id: "sr_1".into(),
                    answer: crate::SecretAnswer::Decline,
                },
                Approve,
            ),
            (
                ClientRequest::InstallHarness {
                    harness: HarnessKind::Codex,
                },
                Admin,
            ),
            (
                ClientRequest::SignInHarness {
                    harness: HarnessKind::Codex,
                    same_machine: false,
                },
                Admin,
            ),
            (
                ClientRequest::SubmitHarnessSignInCode {
                    harness: HarnessKind::ClaudeCode,
                    code: "code".into(),
                },
                Admin,
            ),
            (
                ClientRequest::CancelHarnessSetup {
                    harness: HarnessKind::Codex,
                },
                Admin,
            ),
            // A fork writes a new thread, so a viewer may not ask for one.
            (
                ClientRequest::ForkThread {
                    thread_id: thread(),
                    turn_id: crate::ids::TurnId::new("turn_1"),
                },
                Approve,
            ),
            (
                ClientRequest::ListFailoverOptions {
                    thread_id: thread(),
                },
                View,
            ),
            (
                ClientRequest::FailOver {
                    thread_id: thread(),
                    model: None,
                    account: None,
                },
                Approve,
            ),
            (
                ClientRequest::ForgeListPrCommits {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                },
                View,
            ),
            (
                ClientRequest::ForgeRerunChecks {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    expected_head: None,
                },
                Approve,
            ),
            // Reading what can be done to a PR is a view; doing it is not.
            (
                ClientRequest::ForgeGetPrLifecycle {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                },
                View,
            ),
            (
                ClientRequest::ForgeApplyPrLifecycle {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    expected_head: "0".repeat(40),
                    action: crate::ForgePrLifecycleAction::Close,
                },
                Approve,
            ),
            (
                ClientRequest::ForgeGetPrStack {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                },
                View,
            ),
            (
                ClientRequest::ForgeRestackPrs {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    base_branch: "main".into(),
                    pins: Vec::new(),
                },
                Approve,
            ),
            (
                ClientRequest::ForgeMergePrStack {
                    account_id: None,
                    repo: repo(),
                    base_branch: "main".into(),
                    pins: Vec::new(),
                    method: crate::ForgeLifecycleMergeMethod::Squash,
                },
                Approve,
            ),
            (
                ClientRequest::ForgeListPrArtifacts {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    revision: None,
                },
                View,
            ),
            (
                ClientRequest::ForgeOpenPrArtifact {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    revision: "0".repeat(40),
                    artifact_id: "1".into(),
                },
                View,
            ),
            (
                ClientRequest::ForgeReadPrArtifact {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    revision: "0".repeat(40),
                    artifact_id: "1".into(),
                    path: "index.html".into(),
                    offset: 0,
                },
                View,
            ),
            // The same holds for the discussion.
            (
                ClientRequest::ForgeGetPrReviewTools {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                },
                View,
            ),
            (
                ClientRequest::ForgeListPrChoices {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    kind: crate::ForgePrChoiceKind::Labels,
                    query: String::new(),
                },
                View,
            ),
            (
                ClientRequest::ForgeWritePr {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    write: crate::ForgePrWrite::ResolveThread {
                        thread_id: "T1".into(),
                        resolved: true,
                    },
                },
                Approve,
            ),
            (
                ClientRequest::ForgePrActions {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                },
                View,
            ),
            (
                ClientRequest::ForgeActOnPr {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    head_sha: "abc1234".into(),
                    action: crate::forge::ForgePrAction::Merge {
                        method: crate::forge::ForgeMergeMethod::Squash,
                    },
                },
                Approve,
            ),
            (
                ClientRequest::StartOnPullRequest {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    head_sha: "abc1234".into(),
                    thread: Box::new(ClientRequest::ListHosts),
                },
                Approve,
            ),
            // Linking and watching change thread-owned state; listing them
            // only reads.
            (
                ClientRequest::ListThreadPullRequests {
                    thread_id: thread(),
                },
                View,
            ),
            (
                ClientRequest::ListPrThreads {
                    repo: repo(),
                    number: 1,
                },
                View,
            ),
            (
                ClientRequest::LinkPullRequest {
                    thread_id: thread(),
                    account_id: None,
                    repo: repo(),
                    number: 1,
                },
                Approve,
            ),
            (
                ClientRequest::UnlinkPullRequest {
                    thread_id: thread(),
                    repo: repo(),
                    number: 1,
                },
                Approve,
            ),
            (
                ClientRequest::WatchPullRequest {
                    thread_id: thread(),
                    repo: repo(),
                    number: 1,
                },
                Approve,
            ),
            (
                ClientRequest::UnwatchPullRequest {
                    thread_id: thread(),
                    repo: repo(),
                    number: 1,
                },
                Approve,
            ),
            // Issue reads are view; writing to a tracker and linking a thread
            // are approve. Connecting Linear changes credentials, so admin.
            (
                ClientRequest::ForgeListIssues {
                    account_id: None,
                    repo: repo(),
                    filter: crate::issues::ForgeIssueFilter::Open,
                    page: 1,
                    query: None,
                },
                View,
            ),
            (
                ClientRequest::ForgeUpdateIssue {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    update: crate::issues::ForgeIssueUpdate::default(),
                },
                Approve,
            ),
            (
                ClientRequest::ForgeCommentIssue {
                    account_id: None,
                    repo: repo(),
                    number: 1,
                    body: "Confirmed.".into(),
                },
                Approve,
            ),
            (
                ClientRequest::ForgeCreateIssue {
                    account_id: None,
                    repo: repo(),
                    issue: crate::issues::NewIssue::default(),
                },
                Approve,
            ),
            (
                ClientRequest::LinearCreateIssue {
                    expected: None,
                    project_id: "proj_1".into(),
                    issue: crate::issues::NewIssue::default(),
                },
                Approve,
            ),
            (ClientRequest::ListIssueFilters, View),
            (
                ClientRequest::SaveIssueFilter {
                    filter_id: None,
                    name: "Mine".into(),
                    filter: crate::issues::ForgeIssueFilter::Assigned,
                    query: None,
                },
                Approve,
            ),
            (
                ClientRequest::DeleteIssueFilter {
                    filter_id: "flt_1".into(),
                },
                Approve,
            ),
            (
                ClientRequest::LinearCommentIssue {
                    account_id: "lin_1".into(),
                    issue_id: "iss_1".into(),
                    body: "Shipped.".into(),
                },
                Approve,
            ),
            (
                ClientRequest::LinearSetProjectTeam {
                    project_id: "proj_1".into(),
                    team: None,
                },
                Approve,
            ),
            (
                ClientRequest::LinearRemoveAccount {
                    account_id: "lin_1".into(),
                },
                Admin,
            ),
            (
                ClientRequest::UnlinkIssue {
                    thread_id: thread(),
                    scope: crate::issues::IssueScope::Forge { repo: repo() },
                    issue_id: "1".into(),
                },
                Approve,
            ),
            (
                ClientRequest::LinkIssue {
                    thread_id: thread(),
                    account_id: None,
                    scope: crate::issues::IssueScope::Forge { repo: repo() },
                    issue_id: "1".into(),
                },
                Approve,
            ),
            (
                ClientRequest::ListThreadIssues {
                    thread_id: thread(),
                },
                View,
            ),
            (
                ClientRequest::LinearConnect {
                    api_key: "k".into(),
                },
                Admin,
            ),
            // Jira follows Linear: reads are view, tracker writes and the
            // project choice are approve, credentials are admin.
            (ClientRequest::JiraListAccounts, View),
            (
                ClientRequest::JiraGetIssue {
                    account_id: "jira_1".into(),
                    issue_id: "10001".into(),
                    comments_after: None,
                },
                View,
            ),
            (
                ClientRequest::JiraCommentIssue {
                    account_id: "jira_1".into(),
                    issue_id: "10001".into(),
                    body: "On it.".into(),
                    visibility: Some(crate::jira::JiraCommentVisibility::Internal),
                },
                Approve,
            ),
            (
                ClientRequest::JiraTransitionIssue {
                    account_id: "jira_1".into(),
                    issue_id: "10001".into(),
                    transition_id: "31".into(),
                },
                Approve,
            ),
            (
                ClientRequest::JiraSetProjectBinding {
                    project_id: "proj_1".into(),
                    choice: None,
                },
                Approve,
            ),
            (
                ClientRequest::JiraConnect {
                    site: "acme".into(),
                    email: "alice@example.test".into(),
                    api_token: "t".into(),
                },
                Admin,
            ),
            (
                ClientRequest::JiraRemoveAccount {
                    account_id: "jira_1".into(),
                },
                Admin,
            ),
            (
                ClientRequest::RespondApproval {
                    thread_id: thread(),
                    approval_id: "a".into(),
                    decision: ApprovalDecision::Approve,
                    option_id: None,
                },
                Approve,
            ),
            (ClientRequest::TerminalList { thread_id: None }, Terminal),
            (
                ClientRequest::TerminalShells {
                    host: HostId::new("h"),
                },
                Terminal,
            ),
            (
                ClientRequest::FsDelete {
                    host: HostId::new("h"),
                    workspace: "/w".into(),
                    path: "a".into(),
                    base_etag: None,
                    revert: None,
                },
                Files,
            ),
            (
                ClientRequest::FsFindFiles {
                    host: HostId::new("h"),
                    workspace: "/w".into(),
                    query: "a".into(),
                    limit: 10,
                    progressive: None,
                },
                Files,
            ),
            (
                ClientRequest::FsDownload {
                    host: HostId::new("h"),
                    workspace: "/w".into(),
                    path: "a".into(),
                },
                Files,
            ),
            // A diff carries file contents, so a view-only device must not
            // be able to ask for one.
            (
                ClientRequest::FsDiff {
                    host: HostId::new("h"),
                    workspace: "/w".into(),
                    path: "a".into(),
                    against: crate::fs::DiffAgainst::Head,
                },
                Files,
            ),
            (
                ClientRequest::FsTurnChanges {
                    host: HostId::new("h"),
                    workspace: "/w".into(),
                    thread_id: thread(),
                    turn_id: crate::ids::TurnId::new("turn_1"),
                },
                Files,
            ),
            (
                ClientRequest::FsDiffFiles {
                    host: HostId::new("h"),
                    workspace: "/w".into(),
                    against: crate::fs::DiffAgainst::Base { base: None },
                },
                Files,
            ),
            (
                ClientRequest::FsDiffCommits {
                    host: HostId::new("h"),
                    workspace: "/w".into(),
                    base: None,
                },
                Files,
            ),
            (
                ClientRequest::FsBranches {
                    query: None,
                    limit: None,
                    cursor: None,
                    host: HostId::new("h"),
                    workspace: "/w".into(),
                },
                Files,
            ),
            (ClientRequest::McpList, View),
            (
                ClientRequest::Mcp {
                    request: crate::mcp::McpRequest::PendingApprovals,
                },
                View,
            ),
            (
                ClientRequest::Mcp {
                    request: crate::mcp::McpRequest::RespondApproval {
                        approval_id: "mcp-1".into(),
                        decision: ApprovalDecision::Approve,
                    },
                },
                Approve,
            ),
            // MCP Apps (ADR-149): showing a rendered app is viewing the
            // thread; an app reaching its server acts for the thread; the
            // per-computer switch is the owner's.
            (
                ClientRequest::Mcp {
                    request: crate::mcp::McpRequest::ReadAppDocument {
                        thread_id: thread(),
                        tool_call_id: "call_1".into(),
                        offset: 0,
                        digest: None,
                    },
                },
                View,
            ),
            (
                ClientRequest::Mcp {
                    request: crate::mcp::McpRequest::GetAppTool {
                        thread_id: thread(),
                        tool_call_id: "call_1".into(),
                        tool: "refresh".into(),
                    },
                },
                View,
            ),
            (
                ClientRequest::Mcp {
                    request: crate::mcp::McpRequest::CallAppTool {
                        thread_id: thread(),
                        tool_call_id: "call_1".into(),
                        tool: "refresh".into(),
                        arguments: serde_json::json!({}),
                    },
                },
                Approve,
            ),
            (
                ClientRequest::Mcp {
                    request: crate::mcp::McpRequest::ReadAppResource {
                        thread_id: thread(),
                        tool_call_id: "call_1".into(),
                        uri: "ui://chart/data.json".into(),
                    },
                },
                Approve,
            ),
            (
                ClientRequest::Mcp {
                    request: crate::mcp::McpRequest::SetAppsEnabled {
                        name: "chart".into(),
                        enabled: false,
                    },
                },
                Admin,
            ),
            (
                ClientRequest::Mcp {
                    request: crate::mcp::McpRequest::SetCouncilSettings {
                        opt_in: false,
                        settings: crate::mcp::CouncilSettings::default(),
                    },
                },
                Admin,
            ),
            // Both persist per-thread state, so a view-only device must not
            // be able to send them.
            (
                ClientRequest::SetThreadTab {
                    thread_id: thread(),
                    tab: ThreadTab::Working,
                    pinned: true,
                },
                Approve,
            ),
            (
                ClientRequest::SetThreadRuntimeMode {
                    thread_id: thread(),
                    mode: RuntimeMode::Plan,
                },
                Approve,
            ),
            (
                ClientRequest::SetThreadModel {
                    thread_id: thread(),
                    model: "m".into(),
                },
                Approve,
            ),
            (
                ClientRequest::SetThreadReasoningEffort {
                    thread_id: thread(),
                    effort: Some("high".into()),
                },
                Approve,
            ),
            (
                ClientRequest::SetThreadFast {
                    thread_id: thread(),
                    fast: true,
                },
                Approve,
            ),
            (
                ClientRequest::SwitchThreadHarness {
                    thread_id: thread(),
                    harness: HarnessKind::Codex,
                    agent_id: None,
                    model: "gpt-5".into(),
                },
                Approve,
            ),
            (
                ClientRequest::Snooze {
                    thread_id: thread(),
                    until: None,
                    placement: None,
                },
                Approve,
            ),
            (
                ClientRequest::SettleThread {
                    thread_id: thread(),
                },
                Approve,
            ),
            (
                ClientRequest::UnsettleThread {
                    thread_id: thread(),
                    restore: false,
                    restore_unsettled_at: None,
                    placement: None,
                },
                Approve,
            ),
            (
                ClientRequest::PinThread {
                    thread_id: thread(),
                    order_key: None,
                    section_keys: None,
                },
                Approve,
            ),
            (
                ClientRequest::UnpinThread {
                    thread_id: thread(),
                    placement: None,
                },
                Approve,
            ),
            (
                ClientRequest::ReorderPinnedThread {
                    thread_id: thread(),
                    order_key: "m".into(),
                    section_keys: None,
                },
                Approve,
            ),
            (
                ClientRequest::ReorderActiveThread {
                    thread_id: thread(),
                    order_key: "m".into(),
                    section_keys: None,
                },
                Approve,
            ),
            (
                ClientRequest::SetThreadAutoSettle {
                    thread_id: thread(),
                    enabled: false,
                },
                Approve,
            ),
            (
                ClientRequest::ContinueThread {
                    thread_id: thread(),
                    turn_id: TurnId::new("turn_cut_short"),
                },
                Approve,
            ),
            (
                ClientRequest::SetThreadContinueAfterRestart {
                    thread_id: thread(),
                    enabled: false,
                },
                Approve,
            ),
            (
                ClientRequest::VisitThread {
                    thread_id: thread(),
                },
                Approve,
            ),
            (
                ClientRequest::ArchiveThread {
                    thread_id: thread(),
                },
                Approve,
            ),
            (
                ClientRequest::UnarchiveThread {
                    thread_id: thread(),
                },
                Approve,
            ),
            (
                ClientRequest::MarkThreadUnread {
                    thread_id: thread(),
                },
                Approve,
            ),
            (ClientRequest::GetThreadLifecycleSettings, View),
            // Rebuilding the history holds every thread up meanwhile.
            (ClientRequest::GetJournalSpace, View),
            (ClientRequest::ReclaimJournalSpace, Admin),
            (
                ClientRequest::SetThreadLifecycleSettings {
                    settings: crate::ThreadLifecycleSettings::default(),
                },
                Admin,
            ),
            (
                ClientRequest::SetThreadGroupsEnabled { enabled: true },
                Admin,
            ),
            (
                ClientRequest::PinGroupMember {
                    thread_id: thread(),
                    group_id: "g1".into(),
                    pinned: true,
                },
                Approve,
            ),
            (ClientRequest::McpRemove { name: "x".into() }, Admin),
            (ClientRequest::GetGuestSettings, View),
            (ClientRequest::SetGuestSettings { enabled: true }, Admin),
            (
                ClientRequest::GetGuestSharing {
                    thread_id: thread(),
                },
                View,
            ),
            (
                ClientRequest::ShareThreadWithGuest {
                    thread_id: thread(),
                },
                Admin,
            ),
            (
                ClientRequest::StopGuestSharing {
                    thread_id: thread(),
                },
                Admin,
            ),
            (
                ClientRequest::SendGuestRequest {
                    thread_id: thread(),
                    request_id: "greq_1".into(),
                },
                Approve,
            ),
            (
                ClientRequest::DismissGuestRequest {
                    thread_id: thread(),
                    request_id: "greq_1".into(),
                },
                Approve,
            ),
            // Version reads are harmless; running a package manager is not.
            (ClientRequest::ListHarnessVersions, View),
            // Re-detecting models only runs the installed CLIs' read-only
            // listing, so a view-only device may ask for it. (Configured ACP
            // agents are third-party commands: the daemon re-probes them only
            // for a device that may probe them; see the handler.)
            (
                ClientRequest::ListHarnessModels {
                    host: None,
                    refresh: true,
                    harness: None,
                    agent_id: None,
                },
                View,
            ),
            (ClientRequest::ListAcpAgents, View),
            (ClientRequest::GetAcpAgent { id: "demo".into() }, Admin),
            (
                ClientRequest::AddAcpAgent {
                    agent: crate::acp_agent::AcpAgentSpec {
                        id: "demo".into(),
                        name: "Demo".into(),
                        command: "demo".into(),
                        args: Vec::new(),
                        env: std::collections::BTreeMap::new(),
                        working_dir: crate::acp_agent::AcpWorkingDir::ThreadWorkspace,
                    },
                },
                Admin,
            ),
            (
                ClientRequest::UpdateAcpAgent {
                    id: "demo".into(),
                    agent: crate::acp_agent::AcpAgentSpec {
                        id: "demo".into(),
                        name: "Demo".into(),
                        command: "demo".into(),
                        args: Vec::new(),
                        env: std::collections::BTreeMap::new(),
                        working_dir: crate::acp_agent::AcpWorkingDir::ThreadWorkspace,
                    },
                },
                Admin,
            ),
            (ClientRequest::RemoveAcpAgent { id: "demo".into() }, Admin),
            (ClientRequest::ProbeAcpAgent { id: "demo".into() }, Admin),
            (ClientRequest::ListProviderCatalog, View),
            (ClientRequest::ListAcpRegistry { refresh: false }, Admin),
            (
                ClientRequest::PlanAcpRegistryInstall {
                    registry_id: "demo".into(),
                },
                Admin,
            ),
            (
                ClientRequest::InstallAcpRegistryAgent {
                    confirmation: "plan".into(),
                },
                Admin,
            ),
            (
                ClientRequest::UpdateHarness {
                    harness: crate::common::HarnessKind::ClaudeCode,
                },
                Admin,
            ),
            (
                ClientRequest::PrepareHostUpdate {
                    request_id: "r1".into(),
                },
                Admin,
            ),
            (
                ClientRequest::CommitHostUpdate {
                    request_id: "r1".into(),
                    stop_running_turns: false,
                    stop_terminals: None,
                },
                Admin,
            ),
            (
                ClientRequest::CancelHostUpdate {
                    request_id: "r1".into(),
                },
                Admin,
            ),
            // Holding installs ends the machine's own work for a restart.
            (
                ClientRequest::HoldInstallsForRestart {
                    hold_id: "h1".into(),
                },
                Admin,
            ),
            (
                ClientRequest::ReleaseInstallHold {
                    hold_id: "h1".into(),
                },
                Admin,
            ),
            // Clearing deletes checkouts from disk.
            (ClientRequest::ListWorktrees, View),
            (ClientRequest::GetWorktreeSettings, View),
            (ClientRequest::GetWorktreeCleanup, View),
            (
                ClientRequest::ClearWorktrees {
                    paths: None,
                    force: false,
                    bulk: false,
                    seen: Default::default(),
                },
                Admin,
            ),
            (
                ClientRequest::SetWorktreeSettings {
                    settings: crate::WorktreeSettings::default(),
                },
                Admin,
            ),
            // Reading task lists is harmless; every write schedules work or
            // hands out a webhook URL.
            (ClientRequest::ListSchedules, View),
            (
                ClientRequest::ListScheduleRuns {
                    task_id: crate::ids::ScheduleTaskId::new("sch_1"),
                },
                View,
            ),
            (
                ClientRequest::DeleteSchedule {
                    task_id: crate::ids::ScheduleTaskId::new("sch_1"),
                },
                Admin,
            ),
            (
                ClientRequest::RunScheduleNow {
                    task_id: crate::ids::ScheduleTaskId::new("sch_1"),
                },
                Admin,
            ),
            (ClientRequest::PairingConfirmations, Admin),
            (
                ClientRequest::ConfirmPairing {
                    device_id: DeviceId::new("dev_1"),
                    confirm: true,
                    confirmation_id: None,
                },
                Admin,
            ),
            // Reading the listener state is harmless; changing it, or opening
            // a pairing window that admits a device, is administrative.
            (ClientRequest::GetNetworkAccess, View),
            (ClientRequest::GetRelayStatus, View),
            (ClientRequest::SetNetworkAccess { enabled: true }, Admin),
            (
                ClientRequest::StartConnectSignIn {
                    connect_url: "https://rein.test".into(),
                    provider: "orbit".into(),
                    machine_name: None,
                    expected_user_id: None,
                    replace: false,
                },
                Admin,
            ),
            (ClientRequest::CancelConnectSignIn, Admin),
            (
                ClientRequest::CreateDirectPairing {
                    scopes: Vec::new(),
                    label: None,
                },
                Admin,
            ),
            (ClientRequest::CancelDirectPairing, Admin),
            (ClientRequest::ListDirectDevices, View),
            (
                ClientRequest::RevokeDirectDevice {
                    key: "00".repeat(32),
                },
                Admin,
            ),
        ];
        for (request, expected) in cases {
            assert_eq!(request.required_scope(), expected, "{request:?}");
        }
    }

    #[test]
    fn an_agent_shown_image_needs_exactly_what_reading_the_thread_needs() {
        // ADR-128: the image is part of the thread's messages, so it is never
        // more open than the thread and its attachments, and never less.
        let thread_id = ThreadId::new("th_images");
        let resolve = ClientRequest::ResolveMessageImage {
            thread_id: thread_id.clone(),
            path: "/tmp/shot.png".into(),
        };
        let read = ClientRequest::GetThread {
            thread_id,
            since_seq: 0,
            skip_summaries: false,
            tail_turns: None,
            before_seq: None,
        };
        let blob = ClientRequest::GetBlob {
            id: AttachmentId::from_content(b"x"),
            range: None,
            thumbnail: false,
        };
        assert_eq!(resolve.required_scope(), read.required_scope());
        assert_eq!(resolve.required_scope(), blob.required_scope());
        let json = serde_json::to_value(&resolve).unwrap();
        assert_eq!(json["type"], "resolve_message_image");
    }

    #[test]
    fn forge_add_account_repository_hint_is_optional() {
        let without = serde_json::json!({
            "type": "forge_add_account",
            "forge": "bitbucket",
            "base_url": "https://bitbucket.org",
            "token": "ATBB-token",
            "username": null,
            "source": "bitbucket_access_token",
        });
        let request: ClientRequest = serde_json::from_value(without).unwrap();
        let ClientRequest::ForgeAddAccount { repository, .. } = &request else {
            panic!("expected forge_add_account");
        };
        assert!(repository.is_none(), "the field defaults to no repository");

        let repo = crate::forge::ForgeRepoRef {
            forge: crate::forge::ForgeKind::Bitbucket,
            base_url: "https://bitbucket.org".into(),
            owner: "acme".into(),
            repo: "widget".into(),
        };
        let with = serde_json::json!({
            "type": "forge_add_account",
            "forge": "bitbucket",
            "base_url": "https://bitbucket.org",
            "token": "ATBB-token",
            "username": null,
            "source": "bitbucket_access_token",
            "repository": repo,
        });
        let request: ClientRequest = serde_json::from_value(with).unwrap();
        let ClientRequest::ForgeAddAccount { repository, .. } = request else {
            panic!("expected forge_add_account");
        };
        assert_eq!(repository, Some(repo));
    }

    #[test]
    fn an_older_positioned_attach_is_treated_as_legacy() {
        // The first positioned-reply flag numbered answers by the chunk where
        // the query ended. A client that still sends only that flag must not be
        // trusted as a protocol 2 viewer, so the new field stays false.
        let request: ClientRequest = serde_json::from_value(serde_json::json!({
            "type": "terminal_attach",
            "terminal_id": "term_1",
            "reply_positions": true,
        }))
        .expect("an older client's attach still parses");
        let ClientRequest::TerminalAttach {
            reply_positions_v2,
            snapshot_parts: None,
            ..
        } = request
        else {
            panic!("expected terminal_attach");
        };
        assert!(!reply_positions_v2, "an older reply flag is legacy");

        // A client that omits every flag is legacy too.
        let request: ClientRequest = serde_json::from_value(serde_json::json!({
            "type": "terminal_attach",
            "terminal_id": "term_1",
        }))
        .expect("an attach without flags parses");
        let ClientRequest::TerminalAttach {
            reply_positions_v2, ..
        } = request
        else {
            panic!("expected terminal_attach");
        };
        assert!(!reply_positions_v2);

        let request: ClientRequest = serde_json::from_value(serde_json::json!({
            "type": "terminal_attach",
            "terminal_id": "term_1",
            "reply_positions_v2": true,
        }))
        .expect("a protocol 2 attach parses");
        let ClientRequest::TerminalAttach {
            reply_positions_v2, ..
        } = request
        else {
            panic!("expected terminal_attach");
        };
        assert!(reply_positions_v2);
    }

    #[test]
    fn list_harness_models_defaults_to_a_cached_read_of_every_harness() {
        let request: ClientRequest =
            serde_json::from_str(r#"{"type":"list_harness_models"}"#).unwrap();
        assert_eq!(
            request,
            ClientRequest::ListHarnessModels {
                host: None,
                refresh: false,
                harness: None,
                agent_id: None,
            }
        );
        let request: ClientRequest =
            serde_json::from_str(r#"{"type":"list_proxy_models","profile_id":"proxy_0"}"#).unwrap();
        assert!(matches!(
            request,
            ClientRequest::ListProxyModels { refresh: false, .. }
        ));
    }

    #[test]
    fn a_1_2_client_still_lists_one_harness_on_one_host() {
        // rein 1.2.0 sent `{host, harness}`; it is a cached read of that one
        // harness.
        let request: ClientRequest = serde_json::from_str(
            r#"{"type":"list_harness_models","host":"host_1","harness":"codex"}"#,
        )
        .unwrap();
        assert_eq!(
            request,
            ClientRequest::ListHarnessModels {
                host: Some(HostId::new("host_1")),
                refresh: false,
                harness: Some(HarnessKind::Codex),
                agent_id: None,
            }
        );
    }

    #[test]
    fn an_older_client_sends_no_access_key() {
        // Clients from before access keys send neither field; the toggle
        // keeps its key and the catalogue read is the first key's.
        let request: ClientRequest = serde_json::from_str(
            r#"{"type":"set_proxy_harness_override","profile_id":"proxy_0","harness":"codex","enabled":true}"#,
        )
        .unwrap();
        assert!(matches!(
            request,
            ClientRequest::SetProxyHarnessOverride {
                access_key: None,
                ..
            }
        ));
        let request: ClientRequest = serde_json::from_str(
            r#"{"type":"list_proxy_models","profile_id":"proxy_0","refresh":true}"#,
        )
        .unwrap();
        assert!(matches!(
            request,
            ClientRequest::ListProxyModels {
                access_key: None,
                refresh: true,
                ..
            }
        ));
        let request: ClientRequest = serde_json::from_str(
            r#"{"type":"pick_proxy_failover","profile_id":"proxy_0","current_model":"m","policy":{"strategy":"any_model","max_backoff_level":null}}"#,
        )
        .unwrap();
        assert!(matches!(
            request,
            ClientRequest::PickProxyFailover {
                access_key: None,
                ..
            }
        ));
        let patch: crate::proxy::ProxyProfilePatch = serde_json::from_str(
            r#"{"name":null,"base_url":null,"management_key":null,"api_key":"x","default":null}"#,
        )
        .unwrap();
        assert_eq!(patch.api_key.as_deref(), Some("x"));
        assert!(patch.add_access_keys.is_empty());
        assert!(patch.update_access_keys.is_empty());
        assert!(patch.remove_access_keys.is_empty());
    }

    #[test]
    fn proxy_requests_never_debug_print_a_secret() {
        let secret = ["sec", "ret-value"].concat();
        let draft = crate::proxy::ProxyProfileDraft {
            name: "home".into(),
            base_url: "http://127.0.0.1:8317".into(),
            management_key: Some(secret.clone()),
            api_key: Some(secret.clone()),
            access_keys: vec![crate::proxy::ProxyAccessKeyDraft {
                label: "cheap".into(),
                key: secret.clone(),
            }],
            default: false,
        };
        let mut patch = crate::proxy::ProxyProfilePatch::empty();
        patch.api_key = Some(secret.clone());
        patch.management_key = Some(secret.clone());
        patch.add_access_keys = draft.access_keys.clone();
        patch.update_access_keys = vec![crate::proxy::ProxyAccessKeyUpdate {
            id: "k1".into(),
            label: None,
            key: Some(secret.clone()),
        }];
        let printed = format!("{draft:?} {patch:?}");
        assert!(!printed.contains(&secret), "{printed}");
        assert!(printed.contains("cheap"));
    }

    #[test]
    fn a_stale_client_may_still_send_a_toggle_default_model() {
        // Older clients sent `default_model`; it is ignored, not rejected.
        let request: ClientRequest = serde_json::from_str(
            r#"{"type":"set_proxy_harness_override","profile_id":"proxy_0","harness":"codex","enabled":true,"default_model":"x"}"#,
        )
        .unwrap();
        assert!(matches!(
            request,
            ClientRequest::SetProxyHarnessOverride { enabled: true, .. }
        ));
    }

    #[test]
    fn request_round_trips() {
        let frame = ClientFrame {
            id: 1,
            body: ClientRequest::SetThreadRuntimeMode {
                thread_id: ThreadId::new("th_1"),
                mode: RuntimeMode::Plan,
            },
        };
        let json = serde_json::to_string(&frame).unwrap();
        let back: ClientFrame = serde_json::from_str(&json).unwrap();
        assert_eq!(frame, back);
        assert!(json.contains("\"type\":\"set_thread_runtime_mode\""));
        assert!(json.contains("\"mode\":\"plan\""));
    }

    #[test]
    fn an_old_create_thread_without_thread_controls_still_deserializes() {
        let json = serde_json::json!({
            "type": "create_thread",
            "host": "host_1",
            "harness": "claude_code",
            "workspace_path": "/tmp/work",
            "model": "claude-sonnet-5",
            "prompt": "hello",
            "attachments": [],
        });
        let request: ClientRequest = serde_json::from_value(json).expect("old JSON");
        let ClientRequest::CreateThread {
            runtime_mode,
            reasoning_effort,
            fast,
            ..
        } = request
        else {
            panic!("expected create_thread");
        };
        assert_eq!(runtime_mode, RuntimeMode::ApprovalRequired);
        assert_eq!(reasoning_effort, None);
        assert!(!fast);
    }

    #[test]
    fn a_create_thread_start_id_is_optional_and_round_trips() {
        let json = serde_json::json!({
            "type": "create_thread",
            "host": "host_1",
            "harness": "claude_code",
            "workspace_path": "/tmp/work",
            "model": "m",
            "prompt": "hello",
            "attachments": [],
            "start_id": "0193b2c4-7d1e-7a00-8000-000000000000",
        });
        let request: ClientRequest = serde_json::from_value(json).expect("JSON with a start id");
        let ClientRequest::CreateThread { start_id, .. } = &request else {
            panic!("expected create_thread");
        };
        assert_eq!(
            start_id.as_deref(),
            Some("0193b2c4-7d1e-7a00-8000-000000000000")
        );
        let back: ClientRequest =
            serde_json::from_str(&serde_json::to_string(&request).unwrap()).unwrap();
        assert_eq!(back, request);

        // An old client sends none, and none is written back.
        let old = serde_json::json!({
            "type": "create_thread",
            "host": "host_1",
            "harness": "claude_code",
            "workspace_path": "/tmp/work",
            "model": "m",
            "prompt": "hello",
            "attachments": [],
        });
        let request: ClientRequest = serde_json::from_value(old).expect("old JSON");
        assert!(
            !serde_json::to_string(&request)
                .unwrap()
                .contains("start_id")
        );
    }

    #[test]
    fn link_requests_round_trip_with_stable_tags() {
        let repo = crate::forge::ForgeRepoRef {
            forge: crate::forge::ForgeKind::GitHub,
            base_url: "https://github.com".into(),
            owner: "o".into(),
            repo: "r".into(),
        };
        for request in [
            ClientRequest::LinkPullRequest {
                thread_id: ThreadId::new("th_1"),
                account_id: Some("acct_1".into()),
                repo: repo.clone(),
                number: 4,
            },
            ClientRequest::UnlinkPullRequest {
                thread_id: ThreadId::new("th_1"),
                repo: repo.clone(),
                number: 4,
            },
            ClientRequest::ListThreadPullRequests {
                thread_id: ThreadId::new("th_1"),
            },
            ClientRequest::ListPrThreads {
                repo: repo.clone(),
                number: 4,
            },
            ClientRequest::WatchPullRequest {
                thread_id: ThreadId::new("th_1"),
                repo: repo.clone(),
                number: 4,
            },
            ClientRequest::UnwatchPullRequest {
                thread_id: ThreadId::new("th_1"),
                repo,
                number: 4,
            },
        ] {
            let frame = ClientFrame {
                id: 2,
                body: request.clone(),
            };
            let json = serde_json::to_string(&frame).unwrap();
            let back: ClientFrame = serde_json::from_str(&json).unwrap();
            assert_eq!(frame, back);
        }
    }

    #[test]
    fn a_capabilities_row_from_an_older_daemon_still_parses() {
        let row: crate::forge::ForgeCapabilityEntry = serde_json::from_value(serde_json::json!({
            "forge": "github",
            "capabilities": {
                "device_flow": true,
                "review_threads": true,
                "resolve_threads": true,
                "nested_replies": true,
                "inline_review_comments": true,
                "checks": true,
                "pipelines": false,
                "diff_pagination": true,
                "graphql": true,
                "rerun_checks": true
            }
        }))
        .unwrap();
        assert!(!row.capabilities.conditional_poll);
        assert!(!row.capabilities.pull_request_actions);
    }

    #[test]
    fn old_pickers_request_complete_answers() {
        let files: ClientRequest = serde_json::from_str(
            r#"{"type":"fs_find_files","host":"h","workspace":"/w","query":"","limit":10}"#,
        )
        .unwrap();
        let branches: ClientRequest =
            serde_json::from_str(r#"{"type":"fs_branches","host":"h","workspace":"/w"}"#).unwrap();
        assert!(matches!(
            files,
            ClientRequest::FsFindFiles {
                progressive: None,
                ..
            }
        ));
        assert!(matches!(
            branches,
            ClientRequest::FsBranches {
                query: None,
                limit: None,
                cursor: None,
                ..
            }
        ));
    }

    #[test]
    fn an_fs_delete_without_a_base_etag_still_parses_and_one_with_it_round_trips() {
        let older: crate::ClientRequest = serde_json::from_value(serde_json::json!({
            "type": "fs_delete",
            "host": "h",
            "workspace": "/w",
            "path": "a.ts"
        }))
        .expect("an older delete still parses");
        match &older {
            crate::ClientRequest::FsDelete { base_etag, .. } => assert_eq!(base_etag, &None),
            other => panic!("expected fs_delete, got {other:?}"),
        }
        // Unset, the field stays off the wire, so an older daemon sees the
        // frame it always did.
        let value = serde_json::to_value(&older).unwrap();
        assert!(value.get("base_etag").is_none(), "{value}");

        let guarded = crate::ClientRequest::FsDelete {
            host: crate::HostId::new("h"),
            workspace: "/w".into(),
            path: "a.ts".into(),
            base_etag: Some("etag-1".into()),
            revert: None,
        };
        let value = serde_json::to_value(&guarded).unwrap();
        assert_eq!(value["base_etag"], "etag-1");
        let back: crate::ClientRequest = serde_json::from_value(value).unwrap();
        assert_eq!(back, guarded);
    }

    #[test]
    fn a_once_wrapped_action_reads_back_and_needs_the_scope_of_what_it_wraps() {
        // ADR-210: the wire shape a client writes, read by the daemon.
        let wire = serde_json::json!({
            "type": "once",
            "action_id": "act_1",
            "request": {"type": "rename_thread", "thread_id": "th_a", "title": "Plan"}
        });
        let once: ClientRequest = serde_json::from_value(wire.clone()).unwrap();
        match &once {
            ClientRequest::Once { action_id, request } => {
                assert_eq!(action_id, "act_1");
                assert!(matches!(**request, ClientRequest::RenameThread { .. }));
            }
            other => panic!("unexpected request: {other:?}"),
        }
        assert_eq!(serde_json::to_value(&once).unwrap(), wire);
        assert_eq!(
            once.required_scope(),
            ClientRequest::RenameThread {
                thread_id: ThreadId::new("th_a"),
                title: "Plan".into(),
            }
            .required_scope()
        );
    }
}
