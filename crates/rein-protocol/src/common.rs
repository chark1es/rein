//! Shared value types used by both requests and events.

use crate::ts::TS;
use chrono::{DateTime, Utc};
use serde::{Deserialize, Serialize};
use serde_json::Value;

use crate::ids::{DeviceId, HostId, SubagentId, ThreadId, TurnId};
use crate::rewind::RewindMethod;
use crate::subagents::SubagentState;

/// Match the composer's trimMessage when a person sends text. Remove
/// leading blank lines, keeping the first line's indentation in a block.
pub fn trim_message(text: &str) -> &str {
    // ECMAScript includes the byte order mark and excludes NEXT LINE.
    let space = |c: char| (c.is_whitespace() && c != '\u{85}') || c == '\u{feff}';
    let body = text.trim_end_matches(space);
    let bare = body.trim_start_matches(space);
    if !bare.contains('\n')
        || bare
            .strip_prefix('/')
            .and_then(|s| s.chars().next())
            .is_some_and(|c| c.is_alphabetic() || c.is_ascii_digit())
    {
        return bare;
    }
    let prefix = &body[..body.len() - bare.len()];
    &body[prefix.rfind('\n').map_or(0, |i| i + 1)..]
}

/// The coding harness driving a thread (ADR-005).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum HarnessKind {
    /// Anthropic Claude Code (`claude -p ... stream-json`).
    ClaudeCode,
    /// OpenAI Codex (`codex app-server`).
    Codex,
    /// OpenCode (`opencode serve` over HTTP + SSE).
    Opencode,
    /// Google Antigravity (`agy acp`, ACP-first).
    Antigravity,
    /// A user-configured local ACP command.
    ///
    /// The executable, arguments and environment are stored by the daemon;
    /// the thread names the configured instance in its `agent_id`.
    Acp,
}

impl HarnessKind {
    /// The stable lowercase identifier used in blobatar seeds and config keys.
    pub fn slug(self) -> &'static str {
        match self {
            Self::ClaudeCode => "claude-code",
            Self::Codex => "codex",
            Self::Opencode => "opencode",
            Self::Antigravity => "antigravity",
            Self::Acp => "acp",
        }
    }
}

/// Source-side ownership of a thread during a move (ADR-176).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ComputerMove {
    /// Unique attempt. A stale cancel must never cancel a later move.
    pub id: String,
    /// Account machine id.
    pub computer: HostId,
    /// Display name at the time the move was accepted.
    pub name: String,
    /// Selected registered project on that computer.
    pub project_id: String,
    /// Only Pending and Failed accept messages here.
    pub phase: MovePhase,
}

/// The destination id is known only after its durable receipt.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "state", rename_all = "snake_case")]
pub enum MovePhase {
    /// Waiting for the current turn.
    Pending,
    /// Source fenced, including while confirming a lost reply.
    Departing,
    /// The other computer owns the conversation.
    Departed {
        /// Open this thread there.
        thread_id: ThreadId,
    },
    /// No import committed. Sending here is safe.
    Failed {
        /// Stable reason for translated recovery advice.
        reason: MoveFailure,
    },
}

/// Reasons a move cannot complete.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MoveFailure {
    /// Cannot reach this peer.
    Offline,
    /// Peer lacks the protocol.
    Update,
    /// Labs disabled.
    Disabled,
    /// Repository or project no longer matches.
    Repository,
    /// Destination has local edits.
    Dirty,
    /// Another checkout belonging to this thread still has local work.
    SecondaryCheckout,
    /// Source has no branch.
    Detached,
    /// No upstream or remote tracking base.
    Upstream,
    /// Unsupported submodules.
    Submodules,
    /// Large file storage pointers.
    Lfs,
    /// Transfer budget exceeded.
    Size,
    /// Unresolved conflicts or checkout failure.
    Git,
    /// Harness unavailable.
    Harness,
    /// Outstanding work remains.
    Busy,
    /// Import interrupted before commitment.
    Interrupted,
    /// The source computer stopped allowing moves.
    SourceDisabled,
    /// The destination has no free upload slots.
    DestinationBusy,
    /// The workspace is not a Git checkout root.
    NotRoot,
    /// Git took too long to prepare or restore the snapshot.
    GitTimeout,
    /// The destination could not find the selected CLI.
    HarnessMissing,
    /// The destination could not confirm the CLI version in time.
    HarnessTimeout,
    /// A newer peer refused the move for a reason this version does not know.
    #[serde(other)]
    Unknown,
}

/// Eligible projects on one authenticated account computer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MoveTarget {
    /// Stable machine id.
    pub computer: HostId,
    /// Computer name.
    pub name: String,
    /// Registered checkouts of the same remote.
    pub projects: Vec<MoveProject>,
    /// Why this computer cannot yet receive the thread.
    #[serde(default)]
    pub reason: Option<MoveFailure>,
}

/// A project choice returned by a peer.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct MoveProject {
    /// Registration id, never a client-supplied path.
    pub id: String,
    /// Display path.
    pub path: String,
}

/// The legacy three-tab projection (ADR-004, superseded by ADR-056).
///
/// Kept so clients written before ADR-056 still sort threads: `Working` when
/// the thread is working (with the exit grace), `Settled` when its stored
/// settlement says so, and `Done` for everything else. New clients read
/// [`ThreadSection`] and the stored fields instead.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ThreadTab {
    /// A turn is running or queued, or one just ended inside the grace.
    Working,
    /// Not working and not settled: the Active list of ADR-056.
    Done,
    /// Settled by the person, by the auto-settle sweep or with its parent.
    Settled,
}

/// A stored settlement decision (ADR-056).
///
/// `None` on a thread means "follow the automatic rules". The next message or
/// turn clears it back to `None`, exactly like T3 Code's `settledOverride`.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SettledOverride {
    /// Settled, by hand or by the sweep.
    Settled,
    /// Explicitly brought back (un-settled or pinned out of Settled).
    Active,
}

/// The sidebar section a thread belongs in (ADR-056).
///
/// Precedence follows T3 Code: Snoozed, then Settled, then Pinned, then
/// Working, then Active. A client with its Working section turned off shows
/// Working threads in Active.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ThreadSection {
    /// Pinned by the person, in pin order.
    Pinned,
    /// Waiting on the person or idle; the default list.
    Active,
    /// A turn is running or queued.
    Working,
    /// Hidden until its snooze ends or a hand is raised.
    Snoozed,
    /// Put away by the person, the sweep or its parent.
    Settled,
}

/// The default auto-settle window, in days (ADR-056).
pub const DEFAULT_AUTO_SETTLE_DAYS: u8 = 7;

fn default_auto_settle_days() -> Option<u8> {
    Some(DEFAULT_AUTO_SETTLE_DAYS)
}

fn default_true() -> bool {
    true
}

/// Most snooze options a menu lists (T3 Code's `MAX_SNOOZE_PRESETS`).
pub const MAX_SNOOZE_PRESETS: usize = 8;
/// Longest snooze duration an option may hold: 30 days, in minutes (T3 Code's
/// `MAX_SNOOZE_PRESET_MINUTES`).
pub const MAX_SNOOZE_PRESET_MINUTES: u32 = 30 * 24 * 60;

/// The day a set-time snooze option wakes on. A weekday is its next
/// occurrence after today.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SnoozePresetDay {
    /// Later today; the menu hides it once the time has passed.
    Today,
    /// Tomorrow.
    Tomorrow,
    /// The next Monday after today.
    Monday,
    /// The next Tuesday after today.
    Tuesday,
    /// The next Wednesday after today.
    Wednesday,
    /// The next Thursday after today.
    Thursday,
    /// The next Friday after today.
    Friday,
    /// The next Saturday after today.
    Saturday,
    /// The next Sunday after today.
    Sunday,
}

/// One choice in every snooze menu (T3 Code's `SnoozePresetSetting`): a
/// duration from now, or a local time on a day. The client resolves it in
/// its own time zone when the menu opens.
#[derive(Clone, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum SnoozePresetSetting {
    /// Wake this many minutes after the snooze is picked.
    After {
        /// 1 to [`MAX_SNOOZE_PRESET_MINUTES`].
        minutes: u32,
    },
    /// Wake at a local time on a day.
    At {
        /// The day.
        day: SnoozePresetDay,
        /// Local `HH:MM`, 24-hour.
        time: String,
    },
}

impl SnoozePresetSetting {
    /// Whether the option is in range: a duration of 1 minute to 30 days, or
    /// a `HH:MM` time from 00:00 to 23:59.
    pub fn is_valid(&self) -> bool {
        match self {
            Self::After { minutes } => (1..=MAX_SNOOZE_PRESET_MINUTES).contains(minutes),
            Self::At { time, .. } => {
                let bytes = time.as_bytes();
                bytes.len() == 5
                    && bytes[2] == b':'
                    && bytes
                        .iter()
                        .enumerate()
                        .all(|(index, byte)| index == 2 || byte.is_ascii_digit())
                    && time[..2].parse::<u8>().is_ok_and(|hour| hour < 24)
                    && time[3..].parse::<u8>().is_ok_and(|minute| minute < 60)
            }
        }
    }
}

/// T3 Code's default snooze options: in 1 hour, in 3 hours, this evening at
/// 18:00, tomorrow at 9:00 and next Monday at 9:00.
pub fn default_snooze_presets() -> Vec<SnoozePresetSetting> {
    vec![
        SnoozePresetSetting::After { minutes: 60 },
        SnoozePresetSetting::After { minutes: 180 },
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Today,
            time: "18:00".into(),
        },
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Tomorrow,
            time: "09:00".into(),
        },
        SnoozePresetSetting::At {
            day: SnoozePresetDay::Monday,
            time: "09:00".into(),
        },
    ]
}

/// Another thread's new order key, written by the same request as a drag's
/// move (ADR-056). A drop that runs out of room between two keys re-spreads
/// the whole section, so the neighbours get new keys with it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadOrderKey {
    /// The neighbour. It must already be in the section the keys belong to.
    pub thread_id: ThreadId,
    /// Its new key.
    pub order_key: String,
}

/// Where a request that brings a thread back to Active puts it: a drag
/// into Active, sent as one request so a refusal changes nothing.
///
/// The daemon also clears whatever else keeps the thread out of Active (its
/// pin, its settlement, its snooze) and writes the key, all in one journal
/// write, then writes the neighbours' keys.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ActivePlacement {
    /// The thread's key in Active; `None` while Active is ordered by time.
    #[serde(default)]
    #[ts(optional)]
    pub order_key: Option<String>,
    /// Other Active threads' new keys.
    #[serde(default)]
    #[ts(optional)]
    pub section_keys: Option<Vec<ThreadOrderKey>>,
}

/// Machine-wide thread settings (ADR-056): the auto-settle rules and the
/// snooze options every device's menus list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadLifecycleSettings {
    /// Days of inactivity after which a thread settles, 1 to 90; `None` is
    /// Never. Defaults to 7.
    #[serde(default = "default_auto_settle_days")]
    #[ts(type = "number | null")]
    pub auto_settle_after_days: Option<u8>,
    /// Settle a thread when its linked pull request merges after the
    /// person's last message (T3 Code's `sidebarAutoSettleOnMerge`). A closed
    /// pull request settles the thread either way. Daemons that speak
    /// `thread_lifecycle >= 4` act on it; older ones only store it.
    #[serde(default = "default_true")]
    pub settle_on_merge: bool,
    /// Keep any thread with a linked pull request out of inactivity settling.
    #[serde(default)]
    pub keep_pull_requests: bool,
    /// The snooze menu's options, at most [`MAX_SNOOZE_PRESETS`].
    ///
    /// The daemon always answers with the list. A save that leaves it out
    /// (a client from before snooze options) keeps the stored list rather
    /// than resetting it; an empty list means menus offer only Custom.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub snooze_presets: Option<Vec<SnoozePresetSetting>>,
    /// Continue threads after restarts (ADR-117, T3 Code's setting of the
    /// same name): after an update, a crash or a reboot, a turn rein cut
    /// short continues on its own where the harness can resume its
    /// conversation. On by default; a thread can opt out on its own. A save
    /// from a client that predates it turns it back on.
    #[serde(default = "default_true")]
    #[ts(as = "Option<bool>", optional)]
    pub continue_after_restart: bool,
    /// Thread groups (ADR-145, T3 Code's Labs → Thread groups): this
    /// machine's threads list in their groups on every device, and new
    /// forks join their source's group. Off by default.
    ///
    /// The daemon always answers with a value. A save that leaves it out (a
    /// client from before thread groups) keeps the stored value rather than
    /// turning the feature off.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub thread_groups: Option<bool>,
    /// Allow this computer to send and receive threads (Labs, ADR-176).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub thread_moves: Option<bool>,
    /// Suggest next prompt (ADR-143, T3 Code's setting of the same name):
    /// after a Claude Code or Codex turn completes, the harness predicts the
    /// person's next message and the empty composer offers it. On by default.
    /// The daemon always answers with it; an older daemon omits it, and a
    /// client then hides the switch. A save that leaves it out (a client
    /// from before it) keeps the stored value, like `snooze_presets`, so it
    /// never turns suggestions back on after someone turned them off; a
    /// settings file from before it reads as on.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub suggest_next_prompt: Option<bool>,
    /// Keep this computer awake while agents work (ADR-262): the daemon stops
    /// idle sleep while a turn or a background agent runs. On by default. A
    /// daemon that predates it, or that cannot do it where it runs (inside
    /// WSL), omits it, and a client then offers no switch. A save that leaves
    /// it out keeps the stored value, like `suggest_next_prompt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub keep_awake: Option<bool>,
    /// The most subagents one thread may have at work at once (ADR-273), 1 to
    /// [`MAX_ACTIVE_SUBAGENTS`]; `0` is no limit, the default. It counts a
    /// thread's own direct children, on whatever computer they run.
    /// The daemon always answers with it; an older daemon omits it, and a
    /// client then offers no control. A save that leaves it out keeps the
    /// stored value, like `suggest_next_prompt`.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub max_active_subagents: Option<u8>,
}

/// The highest [`ThreadLifecycleSettings::max_active_subagents`].
pub const MAX_ACTIVE_SUBAGENTS: u8 = 50;

impl Default for ThreadLifecycleSettings {
    fn default() -> Self {
        Self {
            auto_settle_after_days: default_auto_settle_days(),
            settle_on_merge: true,
            keep_pull_requests: false,
            snooze_presets: Some(default_snooze_presets()),
            continue_after_restart: true,
            thread_groups: Some(false),
            thread_moves: Some(false),
            suggest_next_prompt: Some(true),
            keep_awake: Some(true),
            max_active_subagents: Some(0),
        }
    }
}

/// A turn a restart of rein cut short, which has not continued yet
/// (ADR-117).
///
/// Set when the daemon stopped (an update, a quit, a reboot) or crashed
/// while the turn ran. It clears when the thread's next turn starts: the
/// continuation rein sends on its own, the person's **Continue**, or any
/// message they send.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct RestartInterruption {
    /// The interrupted question that can be answered in a new message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub question_id: Option<String>,
    /// The turn that was cut short.
    pub turn_id: crate::ids::TurnId,
    /// When rein stopped it (for a crash, when the restarted daemon found it).
    pub at: DateTime<Utc>,
    /// Whether the harness continues its own conversation on the next start
    /// (Claude Code `--resume`, Codex `thread/resume`, ACP `session/load` or
    /// `session/resume`). When it cannot, **Continue** hands a fresh session
    /// the thread's history instead, and rein never continues it on its own.
    pub native_resume: bool,
}

impl ThreadLifecycleSettings {
    /// Whether the values are in range.
    pub fn is_valid(&self) -> bool {
        self.auto_settle_after_days
            .is_none_or(|days| (1..=90).contains(&days))
            && self
                .max_active_subagents
                .is_none_or(|limit| limit <= MAX_ACTIVE_SUBAGENTS)
            && self.snooze_presets.as_ref().is_none_or(|presets| {
                presets.len() <= MAX_SNOOZE_PRESETS
                    && presets.iter().all(SnoozePresetSetting::is_valid)
            })
    }

    /// The snooze options, or T3's defaults when none were ever stored.
    pub fn snooze_presets_or_default(&self) -> Vec<SnoozePresetSetting> {
        self.snooze_presets
            .clone()
            .unwrap_or_else(default_snooze_presets)
    }

    /// Whether **Suggest next prompt** is on; never stored means on.
    pub fn suggests_next_prompt(&self) -> bool {
        self.suggest_next_prompt.unwrap_or(true)
    }

    /// Whether the computer is kept awake while agents work; never stored
    /// means it is.
    pub fn keeps_awake(&self) -> bool {
        self.keep_awake.unwrap_or(true)
    }

    /// The most subagents one thread may have at work at once, when limited.
    pub fn active_subagent_limit(&self) -> Option<u8> {
        self.max_active_subagents.filter(|limit| *limit > 0)
    }
}

/// Agent state rendered by the orb/static-glyph mapping in `DESIGN.md`.
///
/// This is the exact set of states the design system maps; the UI owns the
/// table that turns each value into an orb mode or a static glyph.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum AgentState {
    /// Alive but not working; an explicit "Keep in Working" pin or queued.
    Idle,
    /// A turn is queued behind another run (alive, not working).
    Queued,
    /// Auto-resume is armed and waiting for the provider's reset clock.
    Scheduled,
    /// The host running the thread is unreachable.
    Unreachable,
    /// Model reasoning.
    Thinking,
    /// Web search, grep or glob.
    Searching,
    /// Reading a file or URL.
    Reading,
    /// Writing a file or producing a diff.
    Editing,
    /// Executing a tool, build or command.
    RunningTool,
    /// A decision is required from the user.
    AwaitingApproval,
    /// A usage limit was hit; auto-resume may be armed.
    RateLimited,
    /// The last action failed.
    Error,
    /// The last turn completed.
    Done,
}

/// How much autonomy a harness session is granted (ADR-005).
///
/// The daemon maps this to the harness's own permission switch; the Claude Code
/// adapter uses `--permission-mode`. A change applies to the live session where
/// the harness can switch in place, or at the next session start.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum RuntimeMode {
    /// Every command, edit and network action needs an approval.
    #[default]
    ApprovalRequired,
    /// File edits are accepted; commands and network access still ask.
    AutoAcceptEdits,
    /// Read, plan and report without changing the workspace.
    ///
    /// Only offered for harnesses with a real plan mode (Claude Code and ACP
    /// agents that advertise one); every other adapter refuses it.
    Plan,
    /// No approvals; the harness may run unattended.
    FullAccess,
}

impl RuntimeMode {
    /// How much autonomy the mode grants, for clamping.
    ///
    /// `Plan` writes nothing, so it sits at the same floor as
    /// `ApprovalRequired`; the two differ in what the agent may *attempt*, not
    /// in whether a write can happen unattended.
    fn autonomy(self) -> u8 {
        match self {
            Self::ApprovalRequired | Self::Plan => 0,
            Self::AutoAcceptEdits => 1,
            Self::FullAccess => 2,
        }
    }

    /// The stricter of `self` and `ceiling`.
    ///
    /// A message queued by an outside agent carries the most autonomy its grant
    /// allows. The turn runs with the thread's own mode clamped to that: raising
    /// the thread's mode afterwards can never lift the ceiling of a message that
    /// was already queued.
    pub fn clamped_to(self, ceiling: Self) -> Self {
        if self.autonomy() <= ceiling.autonomy() {
            self
        } else {
            ceiling
        }
    }
}

/// Whether to run the thread in an isolated worktree.
///
/// `true` asks the daemon to generate a branch name, while a string names the
/// branch explicitly. Serialised untagged so the wire value is a bare JSON
/// boolean or string. An object also names the project's other folders that
/// take part.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(untagged)]
pub enum WorktreeRequest {
    /// Create a worktree on a daemon-generated branch.
    Generated(bool),
    /// Create a worktree checked out from this branch name.
    Named(String),
    /// Create a worktree of the project and of each named project folder.
    /// The daemon settles it into one of the forms above before it stores
    /// the thread, so no journal holds it.
    Folders(crate::project_folders::WorktreeFolders),
}

impl WorktreeRequest {
    /// The branch name to use, or `None` when the daemon must generate one.
    pub fn branch(&self) -> Option<&str> {
        match self {
            Self::Generated(_) => None,
            Self::Named(branch) => Some(branch),
            Self::Folders(chosen) => chosen.branch.as_deref(),
        }
    }

    /// Whether the request actually asks for a worktree.
    pub fn is_requested(&self) -> bool {
        match self {
            Self::Generated(requested) => *requested,
            Self::Named(_) | Self::Folders(_) => true,
        }
    }
}

/// How a turn finished.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum TurnStatus {
    /// The harness reported a normal completion.
    Completed,
    /// The harness reported an error.
    Failed,
    /// The user or daemon interrupted the turn.
    Interrupted,
    /// The agent stopped because its reply hit the output token limit.
    TokenLimit,
    /// The agent stopped because it hit its request limit for this turn.
    TurnLimit,
}

/// Lifecycle state of one tool call.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ToolCallStatus {
    /// The tool is still running.
    Running,
    /// The tool returned successfully.
    Completed,
    /// The tool returned an error.
    Failed,
    /// The approval for the tool was denied.
    Denied,
}

/// The kind of hand a harness is raising.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalKind {
    /// Run a shell command.
    Command,
    /// Apply a file change or diff.
    FileChange,
    /// Use a network, filesystem or provider permission.
    Permission,
    /// Approve a plan before execution.
    Plan,
    /// Answer a question rather than allow an action.
    Question,
}

/// A user's response to an approval request.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ApprovalDecision {
    /// Allow this one action.
    Approve,
    /// Refuse the action.
    Deny,
    /// Abandon the turn.
    Cancel,
}

/// One selectable answer attached to an approval request.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ApprovalOption {
    /// Stable option id echoed back with [`ApprovalDecision`].
    pub id: String,
    /// Human label shown on the standby bar.
    pub label: String,
    /// The decision choosing this option is: a harness's "Deny" or "Cancel"
    /// option is sent as that, never as an approval. Absent for an option
    /// that only names an answer (a question's), which approves.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub decision: Option<ApprovalDecision>,
}

/// One question an agent asks the person (Claude's `AskUserQuestion`,
/// ADR-156).
///
/// A [`ApprovalKind::Question`] hand may carry several. The answer goes back
/// as the approval's `option_id`: a JSON object from each question's
/// [`Self::id`] to the picked suggestion's [`ApprovalQuestionOption::id`]
/// (its label when it has no id), or the person's own words; an array for a
/// multiple choice. A plain string answers every question with the same
/// text. Both ids are opaque (`q1`, `q1.o1`): the adapter maps them back to
/// the agent's own text privately, so a masked question or label still
/// answers correctly.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ApprovalQuestion {
    /// The key the answer is sent back under.
    pub id: String,
    /// A short tag for the question ("Color"), when the agent gave one.
    #[serde(default)]
    pub header: Option<String>,
    /// The question itself.
    pub question: String,
    /// Suggested answers. The person may answer in their own words instead.
    #[serde(default)]
    pub options: Vec<ApprovalQuestionOption>,
    /// Whether more than one option may be picked.
    #[serde(default)]
    pub multi_select: bool,
}

/// One suggested answer to an [`ApprovalQuestion`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ApprovalQuestionOption {
    /// The opaque id an answer names this suggestion by (`q1.o1`), when the
    /// adapter gave one. The label may be masked where it is shown; the
    /// adapter maps the id back to the agent's own label.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub id: Option<String>,
    /// The suggestion as shown, and the answer sent back when it has no id.
    pub label: String,
    /// What picking it means, when the agent said.
    #[serde(default)]
    pub description: Option<String>,
}

/// A subscribed event topic.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum Topic {
    /// Thread list and thread stream events.
    Threads,
    /// Host presence and inventory changes.
    Hosts,
    /// Usage and limit events.
    Usage,
    /// MCP server health and inventory.
    Mcp,
    /// Skill inventory changes.
    Skills,
    /// Pull-request and forge events.
    Forge,
    /// CLIProxyAPI capability and configuration events.
    Proxy,
    /// Memory changes and injections (ADR-085).
    Memory,
    /// Workflow definitions, runs and questions (ADR-152).
    Workflows,
    /// Everything the connection is allowed to see.
    All,
}

/// Identity of the connected client, sent once in [`crate::ClientRequest::Hello`].
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DeviceInfo {
    /// The paired device id.
    pub device_id: DeviceId,
    /// Human display name ("chark's iPhone").
    pub name: String,
    /// `linux`, `macos`, `windows`, `android`, `ios` or `web`.
    pub platform: String,
    /// Client application version.
    pub app_version: String,
}

/// One daemon host as shown in the host list.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct HostSummary {
    /// Host id.
    pub host_id: HostId,
    /// Human label.
    pub name: String,
    /// Operating system or environment ("linux", "wsl:Ubuntu").
    pub platform: String,
    /// Whether a live connection to the daemon exists.
    pub online: bool,
    /// Last time the host was seen.
    pub last_seen: DateTime<Utc>,
    /// Harnesses detected on this host.
    pub harnesses: Vec<HarnessKind>,
    /// Round-trip time of the active transport path, when the client measured
    /// one. The daemon does not know the client's path, so this is `None` on
    /// the wire and the client overlays its own live value.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub latency_ms: Option<u32>,
    /// Physical path carrying the session (`direct`, `tailscale`, `relay`).
    /// Filled by the client from `TransportStatus`; the daemon reports `None`.
    #[serde(default)]
    pub path: Option<crate::transport::TransportPathKind>,
    /// Whether the account owner left this host switched on in Connect
    /// (ADR-057). The daemon never drops its own host from the list, so a
    /// disabled local host is reported with `false` and clients hide it. An
    /// older daemon does not send the field, so a missing value reads as on.
    #[serde(default = "default_true")]
    pub enabled: bool,
    /// True while this host's initial harness CLI detection is still running
    /// in the background after a fast startup (ADR-178). Clients show a
    /// loading skeleton instead of "no harness" until `hosts_changed` delivers
    /// the detected list. Older daemons omit the field (defaults to `false`).
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub harnesses_detecting: bool,
}

/// Token and cost accounting for a turn or a thread (ADR-024).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct Usage {
    /// Prompt tokens, including cached input.
    #[ts(type = "number")]
    pub input_tokens: u64,
    /// Completion tokens.
    #[ts(type = "number")]
    pub output_tokens: u64,
    /// Input tokens served from cache.
    #[ts(type = "number")]
    pub cached_input_tokens: u64,
    /// Input tokens written to the provider's cache, already counted in
    /// `input_tokens`. Providers bill them at their own rate. Omitted (zero)
    /// by a harness that does not report them and by older peers.
    #[serde(default)]
    #[ts(as = "Option<u32>", optional)]
    pub cache_write_tokens: u64,
    /// Cost in millionths of a US dollar, to avoid floating-point drift.
    #[ts(type = "number")]
    pub cost_micros: u64,
    /// Wall-clock duration of the turn.
    #[ts(type = "number")]
    pub duration_ms: u64,
    /// Time spent generating, wall time minus tool time. Set by the meter
    /// when a turn closes; adapters leave it zero.
    #[serde(default)]
    #[ts(type = "number")]
    pub generation_ms: u64,
    /// Output tokens per second of generation time (tool time excluded),
    /// rounded; zero when unknown. Derived by [`Usage::refresh_tps`], never by
    /// a client.
    #[serde(default)]
    #[ts(type = "number")]
    pub tps: u64,
}

impl Usage {
    /// Recomputes [`Usage::tps`] from the output tokens and generation time.
    pub fn refresh_tps(&mut self) {
        self.tps = if self.generation_ms == 0 {
            0
        } else {
            let tokens = u128::from(self.output_tokens) * 1000;
            let millis = u128::from(self.generation_ms);
            u64::try_from((tokens + millis / 2) / millis).unwrap_or(u64::MAX)
        };
    }

    /// Total tokens billed for the turn.
    pub fn total_tokens(&self) -> u64 {
        self.input_tokens.saturating_add(self.output_tokens)
    }

    /// Adds another usage record into this one.
    pub fn merge(&mut self, other: &Self) {
        self.input_tokens = self.input_tokens.saturating_add(other.input_tokens);
        self.output_tokens = self.output_tokens.saturating_add(other.output_tokens);
        self.cached_input_tokens = self
            .cached_input_tokens
            .saturating_add(other.cached_input_tokens);
        self.cache_write_tokens = self
            .cache_write_tokens
            .saturating_add(other.cache_write_tokens);
        self.cost_micros = self.cost_micros.saturating_add(other.cost_micros);
        self.duration_ms = self.duration_ms.saturating_add(other.duration_ms);
        self.generation_ms = self.generation_ms.saturating_add(other.generation_ms);
        self.refresh_tps();
    }
}

/// Where a thread was forked from.
///
/// Only the ids are recorded: the origin title is read from the thread list,
/// so a rename of the source shows in every fork without rewriting them.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ForkRef {
    /// Thread the fork was copied from.
    pub thread_id: ThreadId,
    /// Turn the fork's transcript ends at, inclusive.
    pub turn_id: TurnId,
}

/// What kind of background task a thread waits on.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum WaitTaskKind {
    /// A shell command the agent left running (Claude Code's background Bash).
    Command,
    /// A monitor that reports a command's output line by line.
    Monitor,
    /// A background agent or workflow the harness runs for the thread.
    Agent,
    /// Work the agent named with `background_wait` that rein cannot see.
    Other,
}

/// One thing a thread waits on after its turn ended (ADR-078).
///
/// While a thread has any wait it is not finished: the daemon keeps it
/// Working (ADR-056 background work), clients word it as Waiting, and no
/// "finished" notification is sent for the turn that ended into it. Each wait
/// ends by itself (the PR settles, the task reports, the wake-up runs, the
/// session ends, or its deadline passes), so a thread cannot stay Waiting
/// forever.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ThreadWait {
    /// A watched pull request: a change to its checks, reviews or state
    /// starts a turn.
    PullRequest {
        /// `owner/name`.
        repository: String,
        /// Pull request number.
        number: u32,
    },
    /// Subagent threads this thread started that are still working.
    Subagents {
        /// How many.
        count: u32,
    },
    /// A background task the harness runs for this thread.
    Task {
        /// The harness's own task id.
        task_id: String,
        /// What kind of task it is.
        task: WaitTaskKind,
        /// The harness's or the agent's description, when one was given.
        #[serde(default)]
        label: Option<String>,
        /// When the wait gives up by itself, when it has a deadline.
        #[serde(default)]
        until: Option<DateTime<Utc>>,
    },
    /// A wake-up: a turn starts in this thread at `at`.
    Wakeup {
        /// When the thread wakes.
        at: DateTime<Utc>,
        /// The scheduled task behind it, when rein's scheduler runs it; `None`
        /// for a wake-up the harness keeps itself (Claude Code's
        /// `ScheduleWakeup`).
        #[serde(default)]
        scheduled_task_id: Option<crate::ids::ScheduleTaskId>,
    },
}

/// How the live adapter takes a follow-up.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum SteerMode {
    /// Queue only.
    #[default]
    None,
    /// The provider can take input during a turn.
    Native,
    /// Cancel the observed turn and start the message next.
    Restart,
}

/// Live controls for the named active turn and its follow-ups (ADR-182).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct TurnControls {
    /// Stop requested, awaiting a terminal event.
    #[serde(default)]
    pub stopping: bool,
    /// The Stop deadline passed. Pass this target to ForceStopAgent.
    #[serde(default)]
    #[ts(optional)]
    pub force_stop: Option<String>,
    /// Automatic promotion is paused until the person chooses Send now.
    #[serde(default)]
    pub queue_held: bool,
    /// The first prompt is accepted and this turn still takes input.
    #[serde(default)]
    pub steer_ready: bool,
    /// A session can narrow this based on the executable or handshake.
    #[serde(default)]
    #[ts(optional)]
    pub steer_mode: Option<SteerMode>,
    /// Row promoted into the active turn, so clients can retire it immediately.
    #[serde(default)]
    #[ts(optional)]
    pub promoted: Option<crate::QueuedMessageId>,
}

/// The running turn's provider is retrying a failed request by itself
/// (ADR-201).
///
/// Not a failure: the provider's next output clears it. A client shows it on
/// the running turn ("Retrying (2/10)").
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ProviderRetry {
    /// What the provider said about the failed attempt.
    pub message: String,
    /// Which retry this is, from 1, when the provider counts them.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub attempt: Option<u32>,
    /// How many retries the provider makes, when it says.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub max_attempts: Option<u32>,
}

/// A thread as projected for the list pane.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadSummary {
    /// Present on the source, including after departure. Sent in ordinary upserts.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub computer_move: Option<ComputerMove>,
    /// Thread id.
    pub thread_id: ThreadId,
    /// Thread that delegated this one, when this is a subagent.
    ///
    /// Child threads are hidden from the top-level list unless the filter asks
    /// for them; the subagent panel reads the tree through this field.
    #[serde(default)]
    pub parent_thread_id: Option<ThreadId>,
    /// Host running the thread.
    pub host: HostId,
    /// Harness driving the thread.
    pub harness: HarnessKind,
    /// Harness the conversation was imported from, when it was imported.
    ///
    /// The thread can later switch harness, so this is the one durable answer
    /// to "where did this conversation come from?"; the thread's current
    /// `harness` no longer names it.
    #[serde(default)]
    #[ts(optional)]
    pub imported_from: Option<HarnessKind>,
    /// Configured ACP agent instance, when `harness` is [`HarnessKind::Acp`].
    ///
    /// Older daemons did not have this field; threads written before it
    /// deserialize with `None` and keep running on their built-in harness.
    #[serde(default)]
    #[ts(optional)]
    pub agent_id: Option<String>,
    /// Human title.
    pub title: String,
    /// Whether this thread is a chat: it has no project and runs in its own
    /// folder under the daemon's chats folder.
    ///
    /// Optional in TypeScript: an older daemon does not send it.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub chat: bool,
    /// The client start id the thread was created with
    /// (`create_thread.start_id`), when it had one.
    ///
    /// Lets the client that started the thread match its optimistic row to
    /// this one exactly, rather than guessing from the title or the order.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub start_id: Option<String>,
    /// Workspace path on the host.
    pub workspace_path: String,
    /// Checkout this thread belongs to for grouping, when it differs from the
    /// workspace it runs in.
    ///
    /// A conversation imported from a linked worktree still runs in that
    /// worktree, but it belongs beside the main checkout in the sidebar.
    #[serde(default)]
    #[ts(optional)]
    pub project_path: Option<String>,
    /// Thread and turn this thread was forked from, when it was.
    ///
    /// A fork is otherwise an ordinary thread and holds no live state of its
    /// source, so the origin disappearing never affects it.
    #[serde(default)]
    #[ts(optional)]
    pub forked_from: Option<ForkRef>,
    /// Current git branch of the workspace, when it has one.
    #[serde(default)]
    #[ts(optional)]
    pub branch: Option<String>,
    /// The model the person selected: a model id, or the `default`
    /// placeholder while they never touched it (the harness resolves its own
    /// configuration). This is what a client passes on as the thread's model.
    pub model: String,
    /// What the thread's last session said it runs when that is not `model`
    /// (an ACP agent's current model on a thread left on its default, or a
    /// resumed agent that kept its own). Display only; never sent back as a
    /// selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub reported_model: Option<String>,
    /// Permission autonomy for the thread.
    ///
    /// Older daemons did not report the live setting; their threads
    /// deserialize as [`RuntimeMode::ApprovalRequired`], the old fixed mode.
    #[serde(default)]
    pub runtime_mode: RuntimeMode,
    /// Reasoning effort for the thread, in the harness's own vocabulary.
    ///
    /// `None` leaves the harness on its own default. Harnesses without a real
    /// effort control never report a value here.
    #[serde(default)]
    #[ts(optional)]
    pub reasoning_effort: Option<String>,
    /// Effort values the live session advertised.
    ///
    /// Empty until a session names a catalogue. A configured ACP agent only
    /// reveals its effort option at session start, so the picker fills from
    /// here rather than guessing.
    #[serde(default)]
    pub reasoning_efforts: Vec<String>,
    /// Whether a live session reported its effort catalogue.
    ///
    /// When true, `reasoning_efforts` is that catalogue even when it is empty
    /// (the session offers no level). When false, or from an older daemon, no
    /// live session has described one yet.
    #[serde(default)]
    pub reasoning_efforts_reported: bool,
    /// Model ids the last session advertised.
    ///
    /// Kept with the thread, including across a daemon restart, so a thread
    /// with no live session still offers its last catalogue. Empty until a
    /// session names one. Codex publishes its
    /// `model/list` at session start, and the picker offers exactly those ids
    /// (plus the current one) instead of the adapter's static guess. An older
    /// daemon's thread has none, so the picker falls back to the static list.
    #[serde(default)]
    pub models: Vec<String>,
    /// Whether the thread asks for the harness's fast tier.
    ///
    /// Only harnesses with a real fast tier (Codex service tiers) report this.
    #[serde(default)]
    pub fast: bool,
    /// Fast answers for the models this thread's sessions described.
    ///
    /// The thread keeps every per-model answer its sessions' catalogues
    /// reported, not only the one for its current model, so a client can answer
    /// for a model the thread no longer runs (the new-thread dialog does).
    /// `fast_available` is this map's entry for `model`; a model missing from
    /// it is unknown. `None` is an older daemon that reported only the current
    /// model's answer.
    #[serde(default)]
    #[ts(optional)]
    pub fast_models: Option<std::collections::BTreeMap<String, bool>>,
    /// Whether the thread's current model offers a fast tier.
    ///
    /// The fast tier belongs to the model, not the harness: Codex's catalogue
    /// names it per model, and a thread switched to a model without one must
    /// not be offered the row. The daemon keeps the answer for every model a
    /// session has described, so a switch made with no live session still
    /// answers correctly. `None` means the tier for this model is genuinely
    /// unknown (no session has described it, or an older daemon), and the
    /// client shows no Fast row rather than falling back to the harness.
    #[serde(default)]
    #[ts(optional)]
    pub fast_available: Option<bool>,
    /// Legacy tab projection for clients written before ADR-056.
    pub tab: ThreadTab,
    /// Whether the current placement is where the person just put the thread.
    ///
    /// A settle, un-settle or pin is a placement, not a lifecycle transition:
    /// the client that moved it is not "finishing" a turn, and every other
    /// client sees the same summary. Notifiers stay quiet for a transition
    /// this names.
    #[serde(default)]
    pub placed_by_user: bool,
    /// Whether the thread is pinned (`pinned_at` is set).
    pub pinned: bool,
    /// Snooze expiry while the snooze is in effect (`effective_snoozed`).
    pub snoozed_until: Option<DateTime<Utc>>,
    /// Stored settlement, pins, order and the live working flag (ADR-056).
    ///
    /// Flattened into the summary; every field defaults so an older daemon's
    /// summary still parses.
    ///
    /// Boxed so the summary (and the `ThreadUpserted` event) stays small.
    #[serde(flatten)]
    #[ts(flatten)]
    pub lifecycle: Box<ThreadLifecycleView>,
    /// Last user-authored message or turn activity.
    pub last_activity: DateTime<Utc>,
    /// Current agent state.
    pub agent_state: AgentState,
    /// Cumulative usage for the thread.
    pub usage: Usage,
    /// Time to first token of the most recent metered turn (ADR-024).
    #[serde(default)]
    #[ts(type = "number | null")]
    pub ttft_ms: Option<u64>,
    /// Context window of the active model, as the harness reports it, else as
    /// the proxy catalogue does.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub context_window: Option<u64>,
    /// Tokens the conversation holds now: the latest model request's prompt
    /// and reply, as the harness last reported them. `None` until it does.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub context_tokens: Option<u64>,
    /// Share of the context window `context_tokens` fills, 0-100, when both
    /// are known. Derived here so clients only format it.
    #[serde(default)]
    #[ts(type = "number | null")]
    pub context_fill_percent: Option<u8>,
    /// Whether the thread is raising a hand.
    pub needs_attention: bool,
    /// Guest messages waiting for the owner to send or dismiss (ADR-044).
    #[serde(default)]
    pub pending_guest_requests: u32,
    /// Whether a turn finished after the person last opened the thread.
    pub unread: bool,
    /// When auto-resume will try this thread again, when scheduled (ADR-024).
    #[serde(default)]
    pub resume_at: Option<DateTime<Utc>>,
    /// How this thread's harness drops rewound turns from its own history.
    ///
    /// A client offers **Edit from here** when this is not
    /// [`RewindMethod::Unsupported`], and says which method will run.
    #[serde(default)]
    pub rewind: RewindMethod,
    /// Whether the workspace is the thread's own linked git worktree.
    ///
    /// Only then can a rewind put files back to the pre-message checkpoint;
    /// a thread in the project's main checkout rewinds its conversation only.
    #[serde(default)]
    pub file_rewind: bool,
    /// The limit currently blocking the thread, when one was observed.
    #[serde(default)]
    pub limit: Option<crate::usage::LimitBrief>,
    /// How many messages wait for the thread's next turn.
    ///
    /// The contents are not in the summary: a full queue can be larger than the
    /// paired transport's frame. A client reads them with
    /// [`crate::ClientRequest::GetThreadQueue`] and refetches when
    /// `queue_revision` changes. A queued message is durable and not yet in the
    /// transcript; it is delivered as the next turn's first message, or steered
    /// into the running turn by an explicit Send now.
    #[serde(default)]
    pub queued_count: u32,
    /// A counter that changes whenever the queue's contents or order change.
    ///
    /// Clients compare it with the revision their cached queue came from: a
    /// different value means the cached rows are stale and must be refetched.
    /// It is a per-daemon-run counter, not a durable sequence.
    #[serde(default)]
    #[ts(type = "number")]
    pub queue_revision: u64,
    /// The turn that is running now, when one is.
    ///
    /// A client steers by naming it, so a turn that ended in the meantime is
    /// refused rather than catching a newer one. It stays set while a running
    /// turn is paused by a limit, which is why it is the honest answer to "is a
    /// turn running" and `agent_state` alone is not.
    #[serde(default)]
    #[ts(optional)]
    pub active_turn_id: Option<crate::ids::TurnId>,
    /// Permission mode of the running turn, capped by its ceiling. An unclear switch reports the wider possibility.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub turn_runtime_mode: Option<RuntimeMode>,
    /// The running turn's provider is retrying a failed request (ADR-201).
    /// Absent when it is not, and on older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub provider_retry: Option<ProviderRetry>,
    /// Legacy steering capability. New clients also check the active turn
    /// and its readiness in turn_controls before offering Steer.
    #[serde(default)]
    pub steer: bool,
    /// Absent on older daemons.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub turn_controls: Option<TurnControls>,
    /// What the thread waits on now that its turn ended (ADR-078).
    ///
    /// Non-empty only while background work holds the thread: a client shows
    /// a finished thread with waits as Waiting, not Done. An older daemon
    /// does not send it, so it is optional in TypeScript.
    #[serde(default)]
    #[ts(as = "Option<Vec<ThreadWait>>", optional)]
    pub waits: Vec<ThreadWait>,
    /// Whether the title model is writing a new title for this thread now
    /// (**Regenerate title**, ADR-112). Daemon memory: a restart drops it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    #[ts(as = "Option<bool>", optional)]
    pub title_generating: bool,
    /// Harnesses the thread ran on before its current one, oldest first,
    /// each named once and never the current harness (ADR-112). A row shows
    /// them as a small overlapped stack after a provider switch.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    #[ts(as = "Option<Vec<HarnessKind>>", optional)]
    pub previous_harnesses: Vec<HarnessKind>,
    /// The thread this one is a side chat of, when it is one (ADR-112).
    ///
    /// A side chat is a fork made for one quick question. It is nested under
    /// its parent and never listed as a top-level thread.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub side_chat_of: Option<ThreadId>,
    /// The pull request linked to this thread, newest link first, with the
    /// last state the daemon read for it (ADR-112).
    ///
    /// Boxed so the summary (and the `ThreadUpserted` event) stays small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, as = "Option<ThreadPullRequestBrief>")]
    pub pull_request: Option<Box<ThreadPullRequestBrief>>,
    /// The turn a restart of rein cut short, while it waits to continue
    /// (ADR-117). A client offers **Continue** for it.
    ///
    /// Boxed, like `pull_request`, so the summary (and the `ThreadUpserted`
    /// event) stays small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, as = "Option<RestartInterruption>")]
    pub restart_interrupted: Option<Box<RestartInterruption>>,
    /// Whether this thread continues on its own after a restart, when the
    /// machine's setting allows it (ADR-117). An older daemon omits it.
    #[serde(default = "default_true")]
    #[ts(as = "Option<bool>", optional)]
    pub continue_after_restart: bool,
    /// The thread group this thread is in (ADR-145). The daemon keeps it
    /// whether or not the machine's Thread groups switch is on; a client
    /// lists the thread in its group only while it is on. An older daemon
    /// omits it.
    ///
    /// Boxed, like `pull_request`, so the summary (and the `ThreadUpserted`
    /// event) stays small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, as = "Option<ThreadGroupRef>")]
    pub group: Option<Box<ThreadGroupRef>>,
    /// The harness's prediction of the person's next message (ADR-143).
    ///
    /// Set after a Claude Code or Codex turn completes while the machine's
    /// **Suggest next prompt** is on; cleared when the next turn starts (a
    /// send, a queued message, a turn the harness starts itself), on a rewind
    /// and on a harness switch. Daemon memory: a restart drops it. An older
    /// daemon never sends it.
    ///
    /// Boxed, like `pull_request`, so the summary (and the `ThreadUpserted`
    /// event) stays small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, as = "Option<SuggestedPrompt>")]
    pub suggested_prompt: Option<Box<SuggestedPrompt>>,
    /// The thread's goal (ADR-144): set with `/goal`, kept until cleared,
    /// including after it is met. An older daemon never sends it.
    ///
    /// Boxed, like `pull_request`, so the summary (and the `ThreadUpserted`
    /// event) stays small.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, as = "Option<crate::ThreadGoal>")]
    pub goal: Option<Box<crate::ThreadGoal>>,
}

/// Longest thread group id, in bytes (ADR-145).
pub const THREAD_GROUP_ID_MAX: usize = 64;
/// Longest thread group name, in characters (ADR-145).
pub const THREAD_GROUP_NAME_MAX: usize = 80;

/// A thread group (ADR-145): threads with a shared goal, listed together in
/// the sidebar across projects and computers.
///
/// A group has no record of its own. Each member thread carries the group on
/// its own computer, and clients merge members by `id`, so one group can
/// span computers. The newest name wins: `named_at` (with the name as a tie
/// break) decides which name every computer converges on.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadGroup {
    /// Random id the client or daemon that made the group chose, 1 to 64 of
    /// `A-Z a-z 0-9 _ -`. Two groups with the same name stay apart.
    pub id: String,
    /// The group's name, one line, 1 to 80 characters.
    pub name: String,
    /// When the name was last set.
    pub named_at: DateTime<Utc>,
}

impl ThreadGroup {
    /// Why this group cannot be stored, when it cannot.
    pub fn check(&self) -> Result<(), String> {
        if self.id.is_empty()
            || self.id.len() > THREAD_GROUP_ID_MAX
            || !self
                .id
                .bytes()
                .all(|byte| byte.is_ascii_alphanumeric() || byte == b'_' || byte == b'-')
        {
            return Err(
                "a thread group id is 1 to 64 letters, digits, underscores or hyphens".into(),
            );
        }
        let name = self.name.trim();
        if name.is_empty() || name != self.name {
            return Err("a thread group name cannot be empty or start or end with a space".into());
        }
        if name.chars().count() > THREAD_GROUP_NAME_MAX {
            return Err("a thread group name is at most 80 characters".into());
        }
        if name.chars().any(char::is_control) {
            return Err("a thread group name must be one line".into());
        }
        Ok(())
    }

    /// Whether this name is newer than `other`'s: a later `named_at`, or the
    /// same moment and a name that sorts later, so every computer and every
    /// device settles on the same one.
    pub fn named_after(&self, other: &ThreadGroup) -> bool {
        (self.named_at, &self.name) > (other.named_at, &other.name)
    }

    /// A thread title as a group name: one line, at most 80 characters, cut
    /// between characters; `fallback` when nothing is left.
    pub fn name_from_title(title: &str, fallback: &str) -> String {
        let one_line = title
            .split(|c: char| c.is_whitespace() || c.is_control())
            .filter(|part| !part.is_empty())
            .collect::<Vec<_>>()
            .join(" ");
        let cut: String = one_line.chars().take(THREAD_GROUP_NAME_MAX).collect();
        let cut = cut.trim().to_owned();
        if cut.is_empty() {
            fallback.to_owned()
        } else {
            cut
        }
    }
}

/// A thread's group as its summary carries it (ADR-145).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadGroupRef {
    /// The group's id.
    pub id: String,
    /// The name this computer last stored for it.
    pub name: String,
    /// When that name was set.
    pub named_at: DateTime<Utc>,
    /// When this thread joined the group. A group lists its threads in the
    /// order they joined.
    pub joined_at: DateTime<Utc>,
}

impl ThreadGroupRef {
    /// The group, without this thread's join time.
    pub fn group(&self) -> ThreadGroup {
        ThreadGroup {
            id: self.id.clone(),
            name: self.name.clone(),
            named_at: self.named_at,
        }
    }
}

/// A predicted next message the empty composer offers (ADR-143).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct SuggestedPrompt {
    /// The predicted message, as the person would type it.
    pub text: String,
    /// The completed turn it was predicted after. A client keys a dismissal
    /// by it, so dismissing one suggestion never hides the next.
    pub turn_id: crate::ids::TurnId,
}

/// A thread row's linked pull request and its last read state (ADR-112).
///
/// The state is what the daemon's most recent forge read of this PR said:
/// linking it, opening its details, a watch poll or the auto-settle check.
/// `None` until a read has happened since the daemon started. Clients show it
/// as the last known state, never as live.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadPullRequestBrief {
    /// PR/MR number.
    pub number: u32,
    /// Repository, as `owner/name`.
    pub repo: String,
    /// Open, draft, merged or closed, from the last read.
    #[serde(default)]
    #[ts(optional)]
    pub state: Option<crate::forge::ForgePrState>,
    /// Aggregate check state from the last read.
    #[serde(default)]
    #[ts(optional)]
    pub checks: Option<crate::forge::ForgeChecksState>,
    /// Browser URL, once a read reported it.
    #[serde(default)]
    #[ts(optional)]
    pub web_url: Option<String>,
}

/// The ADR-056 lifecycle facts of one thread, flattened into
/// [`ThreadSummary`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadLifecycleView {
    /// The section the thread belongs in (ADR-056).
    ///
    /// Older daemons do not send it; their clients keep reading `tab`.
    #[serde(default)]
    #[ts(optional)]
    pub section: Option<ThreadSection>,
    /// When the thread was created.
    #[serde(default)]
    #[ts(optional)]
    pub created_at: Option<DateTime<Utc>>,
    /// The stored settlement decision, if any.
    #[serde(default)]
    #[ts(optional)]
    pub settled_override: Option<SettledOverride>,
    /// When the thread settled; backdated to its last activity by the sweep.
    #[serde(default)]
    #[ts(optional)]
    pub settled_at: Option<DateTime<Utc>>,
    /// When the thread last came back from Settled.
    #[serde(default)]
    #[ts(optional)]
    pub unsettled_at: Option<DateTime<Utc>>,
    /// When the thread was archived; absent while it is not.
    ///
    /// Its `section` stays Settled, so a client that predates the archive
    /// lists it there. Every other client leaves it out of its lists and
    /// counts. A thread that is only settled never has it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub archived_at: Option<DateTime<Utc>>,
    /// When the thread was pinned.
    #[serde(default)]
    #[ts(optional)]
    pub pinned_at: Option<DateTime<Utc>>,
    /// Fractional order key inside Pinned; smaller sorts higher.
    #[serde(default)]
    #[ts(optional)]
    pub pin_order_key: Option<String>,
    /// Fractional order key inside Active.
    #[serde(default)]
    #[ts(optional)]
    pub active_order_key: Option<String>,
    /// The stored snooze expiry, kept even while a raised hand shows the
    /// thread early.
    #[serde(default)]
    #[ts(optional)]
    pub snooze_until: Option<DateTime<Utc>>,
    /// When the current snooze was set.
    #[serde(default)]
    #[ts(optional)]
    pub snoozed_at: Option<DateTime<Utc>>,
    /// Set when the person chose Never for this thread's auto-settle.
    #[serde(default)]
    #[ts(optional)]
    pub auto_settle_disabled_at: Option<DateTime<Utc>>,
    /// Whether the thread is working now, including the 2-second exit grace.
    ///
    /// Optional in TypeScript: an older daemon does not send it.
    #[serde(default)]
    #[ts(as = "Option<bool>", optional)]
    pub working: bool,
    /// The last message sent into the thread as the user role.
    #[serde(default)]
    #[ts(optional)]
    pub last_user_message_at: Option<DateTime<Utc>>,
    /// The last turn's request time.
    #[serde(default)]
    #[ts(optional)]
    pub last_turn_requested_at: Option<DateTime<Utc>>,
    /// When the last turn completed.
    #[serde(default)]
    #[ts(optional)]
    pub last_turn_completed_at: Option<DateTime<Utc>>,
    /// When the thread last stopped working.
    #[serde(default)]
    #[ts(optional)]
    pub returned_at: Option<DateTime<Utc>>,
    /// When the person last opened the thread.
    #[serde(default)]
    #[ts(optional)]
    pub last_visited_at: Option<DateTime<Utc>>,
}

/// One message waiting for a thread's next turn.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct QueuedMessage {
    /// Stable id used to edit, remove, move or steer this message.
    pub message_id: crate::ids::QueuedMessageId,
    /// The id supplied by the original sender, when one was supplied.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub client_message_id: Option<String>,
    /// Changes on edits or delivery warnings, independently of other messages or a restart.
    #[serde(default)]
    #[ts(as = "Option<f64>", optional)]
    pub revision: u64,
    /// Message text.
    pub text: String,
    /// Attachments delivered with the message, in the order they were added.
    #[serde(default)]
    pub attachments: Vec<crate::blob::Attachment>,
    /// When the message was queued.
    pub queued_at: DateTime<Utc>,
    /// Whether Send now can steer this row into the running turn.
    ///
    /// A row with its own permission ceiling, or one waiting on a harness
    /// without mid-turn input, is moved to the front instead. The hint and the
    /// button use this so they never promise a steer the daemon will not make.
    #[serde(default)]
    pub steerable: bool,
    /// Whether this row may already have reached the agent once.
    ///
    /// Set when the daemon stopped after handing the message to the adapter
    /// but before it knew the outcome. The row is never sent automatically;
    /// the person can send it again or discard it.
    #[serde(default)]
    pub delivery_unknown: bool,
}

/// The most queue bytes one response carries.
///
/// A full queue is unbounded, but a paired transport refuses a frame over its
/// limit, so no response may carry the whole thing. Half the default 512 KiB
/// frame leaves room for the envelope and for the one message that overflows
/// the budget (a message that was queued had to arrive in a frame that fit).
pub const QUEUE_PAGE_BYTES: usize = 256 * 1024;

/// The most messages one queue page carries, whatever their size.
pub const QUEUE_PAGE_MESSAGES: usize = 100;

/// Selects one bounded page of `queued`, starting after `offset` messages.
///
/// Whole messages are only, in queue order: a page never splits a message, so a
/// client renders exactly what the person saved. The first message after
/// `offset` is always included, even when it alone is larger than
/// [`QUEUE_PAGE_BYTES`]; every message that could be queued had to fit a
/// transport frame to get there.
pub fn queue_page(queued: &[QueuedMessage], offset: usize) -> Vec<QueuedMessage> {
    let mut page = Vec::new();
    let mut bytes = 0usize;
    for message in queued.iter().skip(offset).take(QUEUE_PAGE_MESSAGES) {
        let size = serde_json::to_vec(message)
            .map(|encoded| encoded.len())
            .unwrap_or_default();
        if !page.is_empty() && bytes + size > QUEUE_PAGE_BYTES {
            break;
        }
        bytes += size;
        page.push(message.clone());
    }
    page
}

/// One thread setting a harness switch had to drop.
///
/// The new harness does not offer the setting the old one was using, so the
/// daemon records the value it dropped and the client can say which ones it
/// was. The value is display-ready: a mode is its protocol slug and an effort
/// is the harness's own word.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct DroppedSetting {
    /// Which setting was dropped.
    pub setting: DroppedSettingKind,
    /// The value the thread had before the switch.
    pub value: String,
}

/// A thread setting a switch can drop.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum DroppedSettingKind {
    /// The permission mode the old harness could run in.
    RuntimeMode,
    /// The reasoning effort the old harness accepted.
    ReasoningEffort,
    /// The old harness's fast tier.
    Fast,
}

/// One completed stream item.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum Item {
    /// A user, assistant or system message.
    Message {
        /// Stable item id.
        item_id: String,
        /// Who authored the message.
        role: MessageRole,
        /// Message text.
        text: String,
        /// Attachments delivered with the message, in the order they were sent.
        #[serde(default)]
        attachments: Vec<crate::blob::Attachment>,
    },
    /// A tool call and its result.
    ToolCall {
        /// Stable item id.
        item_id: String,
        /// The completed tool call.
        tool_call: ToolCall,
    },
    /// A parent delegated work to a child thread.
    ///
    /// Rendered inline on the parent transcript as the subagent orb plus its
    /// task and live state. The child thread itself is a normal thread with
    /// `parent_thread_id` set.
    Delegated {
        /// Stable item id.
        item_id: String,
        /// Subagent record this row follows.
        subagent_id: SubagentId,
        /// Child thread, once its row exists.
        thread_id: Option<ThreadId>,
        /// Task text.
        task: String,
        /// Harness driving the child.
        harness: HarnessKind,
        /// Host running the child.
        host: HostId,
        /// Model slug.
        model: String,
        /// Delegation lifecycle state.
        state: SubagentState,
        /// Orb/glyph state of the child.
        agent_state: AgentState,
    },
}

/// Author of a stream message.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MessageRole {
    /// The human.
    User,
    /// The agent.
    Assistant,
    /// The daemon or harness.
    System,
}

/// One step in an agent-authored plan.
///
/// ACP agents publish plans as a whole list on every `plan` update. The
/// status and priority stay strings so a vendor value this build does not know
/// is passed through instead of dropped.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct PlanStep {
    /// Step text as the agent wrote it.
    pub content: String,
    /// `pending`, `in_progress` or `completed`; other values pass through.
    pub status: String,
    /// `high`, `medium` or `low`; other values pass through.
    #[serde(default)]
    pub priority: String,
}

/// A tool call rendered as one collapsible row.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ToolCall {
    /// Stable tool-call id.
    pub tool_call_id: String,
    /// Tool name ("Bash", "Edit", "WebSearch").
    pub name: String,
    /// Current status.
    pub status: ToolCallStatus,
    /// One-line collapsed summary.
    pub summary: String,
    /// Raw arguments, if safe to show.
    pub input: Option<Value>,
    /// The adapter recognized a command even when its display name is custom.
    /// Older journal entries have no kind hint, so readers still recognize
    /// the standard command names.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub is_command: Option<bool>,
    /// Raw result preview, if safe to show.
    pub output: Option<String>,
    /// When the call started.
    pub started_at: DateTime<Utc>,
    /// When the call finished, if it did.
    pub completed_at: Option<DateTime<Utc>>,
    /// What the call changed or found, derived in Rust from the tool's own
    /// result: the diffstat of an edit, the match count of a search. `None`
    /// for tools that report neither, or while the call is still running.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub stats: Option<ToolStats>,
    /// The MCP App this call rendered (ADR-149): the tool declared a `ui://`
    /// view and the call went through the hub. `None` for every other tool.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub mcp_app: Option<Box<crate::mcp::McpAppRef>>,
}

/// What a search counted.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum MatchUnit {
    /// Matching lines or occurrences.
    Matches,
    /// Matching files or paths (a glob, or a search that lists files).
    Files,
}

/// The one-number summary a tool row shows next to its name.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(tag = "kind", rename_all = "snake_case")]
pub enum ToolStats {
    /// An edit or write: lines added and removed.
    Diff {
        /// Lines added.
        added: u32,
        /// Lines removed.
        removed: u32,
    },
    /// A search: how many results it returned.
    Matches {
        /// The count.
        count: u32,
        /// What was counted.
        unit: MatchUnit,
    },
    /// A test run: how many tests passed and failed.
    Tests {
        /// Tests that passed.
        passed: u32,
        /// Tests that failed.
        failed: u32,
    },
}

/// Filter applied by [`crate::ClientRequest::ListThreads`].
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadFilter {
    /// Restrict to these legacy tabs; empty means every tab.
    pub tabs: Vec<ThreadTab>,
    /// Restrict to one host.
    pub host: Option<HostId>,
    /// Restrict to one harness.
    pub harness: Option<HarnessKind>,
    /// Case-insensitive title search.
    pub search: Option<String>,
    /// Include snoozed threads in the result set.
    pub include_snoozed: bool,
    /// Include subagent child threads in the result set.
    ///
    /// Child rows are hidden by default so the top-level list and inbox stay
    /// about the user's own conversations; opening a parent asks for them
    /// explicitly.
    #[serde(default)]
    pub include_children: bool,
    /// Include side chats (ADR-112) even when `include_children` is off.
    ///
    /// A client keeps side chats beside the top-level list so it can show
    /// them under their thread and open one by its link after a reload; its
    /// own partition keeps them out of the rows. Subagents stay hidden.
    #[serde(default)]
    pub include_side_chats: bool,
}

/// What a [`crate::ClientRequest::SearchThreads`] hit matched (ADR-110).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
#[serde(rename_all = "snake_case")]
pub enum ThreadSearchHitKind {
    /// A message in the thread's conversation.
    Message,
    /// A pull request linked to the thread.
    PullRequest,
}

/// One thread a search found, with the first thing in it that matched.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize, TS)]
pub struct ThreadSearchHit {
    /// Thread that matched.
    pub thread_id: ThreadId,
    /// What matched.
    pub kind: ThreadSearchHitKind,
    /// Who wrote the matching message; absent for a pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub role: Option<MessageRole>,
    /// A short excerpt around the match, or the pull request's
    /// `owner/repo#number`.
    pub snippet: String,
    /// Journal sequence of the matching message; absent for a pull request.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional, type = "number")]
    pub seq: Option<u64>,
    /// Turn containing the quoted message, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub turn_id: Option<TurnId>,
    /// Message within that turn, when known.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    #[ts(optional)]
    pub item_id: Option<String>,
}

/// Percent (0-100) of a context `window` that `used` tokens fill, rounded
/// down; `None` unless both are known.
///
/// `used` is what the conversation holds now (the latest request's prompt
/// and reply), never the thread's billed total: every request re-reads the
/// conversation, so the billed total passes the window within a few turns.
pub fn context_fill_percent(used: Option<u64>, window: Option<u64>) -> Option<u8> {
    let window = window.filter(|window| *window > 0)?;
    let filled = u128::from(used?) * 100 / u128::from(window);
    Some(u8::try_from(filled.min(100)).unwrap_or(100))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn harness_slugs_match_the_seed_scheme() {
        assert_eq!(HarnessKind::ClaudeCode.slug(), "claude-code");
        assert_eq!(HarnessKind::Antigravity.slug(), "antigravity");
        assert_eq!(HarnessKind::Acp.slug(), "acp");
    }

    #[test]
    fn tps_excludes_tool_time_and_context_fill_is_capped() {
        let mut usage = Usage {
            output_tokens: 500,
            input_tokens: 1_500,
            duration_ms: 20_000,
            generation_ms: 5_000,
            ..Usage::default()
        };
        usage.refresh_tps();
        // 500 tokens over 5 s of generation, not 20 s of wall time.
        assert_eq!(usage.tps, 100);
        assert_eq!(context_fill_percent(Some(2_000), Some(4_000)), Some(50));
        assert_eq!(context_fill_percent(Some(2_000), Some(100)), Some(100));
        assert_eq!(context_fill_percent(Some(2_000), None), None);
        assert_eq!(context_fill_percent(None, Some(4_000)), None);
        assert_eq!(Usage::default().tps, 0);
    }

    #[test]
    fn usage_merge_saturates_instead_of_overflowing() {
        let mut usage = Usage {
            input_tokens: u64::MAX,
            ..Usage::default()
        };
        usage.merge(&Usage {
            input_tokens: 10,
            output_tokens: 2,
            ..Usage::default()
        });
        assert_eq!(usage.input_tokens, u64::MAX);
        assert_eq!(usage.output_tokens, 2);
        assert_eq!(usage.total_tokens(), u64::MAX);
    }

    #[test]
    fn an_old_thread_summary_without_an_agent_id_still_deserializes() {
        let json = serde_json::json!({
            "thread_id": "th_old",
            "host": "host_local",
            "harness": "claude_code",
            "title": "old thread",
            "workspace_path": "/tmp/work",
            "model": "claude-sonnet-5",
            "tab": "settled",
            "pinned": false,
            "snoozed_until": null,
            "last_activity": "2026-01-01T00:00:00Z",
            "agent_state": "idle",
            "usage": Usage::default(),
            "needs_attention": false,
            "unread": false
        });
        let summary: ThreadSummary = serde_json::from_value(json).expect("old JSON");
        assert_eq!(summary.agent_id, None);
        assert_eq!(summary.harness, HarnessKind::ClaudeCode);
        // A thread written before thread controls had no live settings: it
        // deserializes on the fixed mode it was created with.
        assert_eq!(summary.runtime_mode, RuntimeMode::ApprovalRequired);
        assert_eq!(summary.reasoning_effort, None);
        assert!(!summary.fast);
    }

    #[test]
    fn an_old_thread_summary_without_pending_guest_requests_still_deserializes() {
        // Written by a daemon that predates guest links.
        let json = serde_json::json!({
            "thread_id": "th_pre_guest",
            "host": "host_local",
            "harness": "codex",
            "title": "before guest links",
            "workspace_path": "/tmp/work",
            "model": "gpt-5",
            "tab": "working",
            "pinned": false,
            "last_activity": "2026-01-01T00:00:00Z",
            "agent_state": "idle",
            "usage": Usage::default(),
            "needs_attention": false,
            "unread": false
        });
        let summary: ThreadSummary = serde_json::from_value(json).expect("old JSON");
        assert_eq!(summary.pending_guest_requests, 0);
    }

    #[test]
    fn a_thread_summary_round_trips_its_thread_controls() {
        let mut summary = summary_with(None, None);
        summary.runtime_mode = RuntimeMode::Plan;
        summary.reasoning_effort = Some("xhigh".into());
        summary.fast = true;

        let json = serde_json::to_string(&summary).expect("serialise the summary");
        let decoded: ThreadSummary = serde_json::from_str(&json).expect("parse the summary");
        assert_eq!(decoded, summary);
        assert_eq!(decoded.runtime_mode, RuntimeMode::Plan);
        assert_eq!(decoded.reasoning_effort.as_deref(), Some("xhigh"));
        assert!(decoded.fast);
    }

    fn summary_with(
        resume_at: Option<DateTime<Utc>>,
        limit: Option<crate::usage::LimitBrief>,
    ) -> ThreadSummary {
        ThreadSummary {
            computer_move: None,
            thread_id: ThreadId::new("th_summary"),
            parent_thread_id: None,
            host: HostId::new("host_test"),
            harness: HarnessKind::ClaudeCode,
            imported_from: None,
            agent_id: None,
            title: "usage limit".into(),
            workspace_path: "/tmp/work".into(),
            project_path: None,
            forked_from: None,
            branch: Some("rein/usage-limit".into()),
            model: "claude-sonnet-5".into(),
            reported_model: None,
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            reasoning_efforts: Vec::new(),
            reasoning_efforts_reported: false,
            models: Vec::new(),
            fast: false,
            fast_models: None,
            fast_available: None,
            tab: ThreadTab::Working,
            placed_by_user: false,
            pinned: false,
            snoozed_until: None,
            last_activity: Utc::now(),
            agent_state: AgentState::Scheduled,
            usage: Usage::default(),
            ttft_ms: None,
            context_window: None,
            context_tokens: None,
            context_fill_percent: None,
            needs_attention: false,
            pending_guest_requests: 0,
            unread: false,
            resume_at,
            limit,
            rewind: Default::default(),
            file_rewind: false,
            queued_count: 0,
            queue_revision: 0,
            active_turn_id: None,
            turn_runtime_mode: None,
            provider_retry: None,
            steer: false,
            turn_controls: None,
            lifecycle: Box::default(),
            chat: false,
            start_id: None,
            waits: Vec::new(),
            title_generating: false,
            previous_harnesses: Vec::new(),
            side_chat_of: None,
            pull_request: None,
            restart_interrupted: None,
            continue_after_restart: true,
            group: None,
            suggested_prompt: None,
            goal: None,
        }
    }

    #[test]
    fn a_thread_summary_round_trips_its_lifecycle_flattened() {
        let at = Utc::now();
        let mut summary = summary_with(None, None);
        summary.tab = ThreadTab::Settled;
        *summary.lifecycle = ThreadLifecycleView {
            section: Some(ThreadSection::Settled),
            created_at: Some(at),
            settled_override: Some(SettledOverride::Settled),
            settled_at: Some(at),
            archived_at: Some(at),
            pin_order_key: Some("m".into()),
            working: true,
            last_visited_at: Some(at),
            ..ThreadLifecycleView::default()
        };
        let value = serde_json::to_value(&summary).expect("serialise the summary");
        // Flattened: the new fields sit beside `tab`, not in a nested object.
        assert_eq!(value["settled_override"], "settled");
        assert_eq!(value["section"], "settled");
        assert!(value["archived_at"].is_string());
        assert!(value.get("lifecycle").is_none());
        let decoded: ThreadSummary = serde_json::from_value(value).expect("parse the summary");
        assert_eq!(decoded, summary);
    }

    #[test]
    fn an_old_thread_summary_has_no_lifecycle_facts() {
        let json = serde_json::json!({
            "thread_id": "th_pre_lifecycle",
            "host": "host_local",
            "harness": "codex",
            "title": "before ADR-056",
            "workspace_path": "/tmp/work",
            "model": "gpt-5",
            "tab": "done",
            "pinned": false,
            "last_activity": "2026-01-01T00:00:00Z",
            "agent_state": "idle",
            "usage": Usage::default(),
            "needs_attention": false,
            "unread": false
        });
        let summary: ThreadSummary = serde_json::from_value(json).expect("old JSON");
        assert_eq!(*summary.lifecycle, ThreadLifecycleView::default());
    }

    #[test]
    fn thread_summary_round_trips_resume_and_limit_state() {
        let at = Utc::now();
        let summary = summary_with(
            Some(at),
            Some(crate::usage::LimitBrief {
                harness: Some(HarnessKind::ClaudeCode),
                reset_at: Some(at),
                message: Some("usage limit reached".into()),
            }),
        );

        let json = serde_json::to_string(&summary).expect("serialise the summary");
        let decoded: ThreadSummary = serde_json::from_str(&json).expect("parse the summary");
        assert_eq!(decoded, summary);
        assert_eq!(decoded.resume_at, Some(at));
        assert_eq!(
            decoded.limit.and_then(|limit| limit.reset_at),
            Some(at),
            "the inbox can show the reset without opening the thread"
        );
    }

    #[test]
    fn thread_summary_without_metering_state_omits_it() {
        let summary = summary_with(None, None);
        let json = serde_json::to_value(&summary).expect("serialise the summary");
        assert!(json["resume_at"].is_null());
        assert!(json["limit"].is_null());
    }

    #[test]
    fn messages_keep_the_first_lines_indent_except_for_commands() {
        assert_eq!(
            super::trim_message("\n  \n    if (a) {\n      b();\n    }\n\n"),
            "    if (a) {\n      b();\n    }"
        );
        assert_eq!(
            super::trim_message("\r\n\tone\r\n\ttwo\r\n"),
            "\tone\r\n\ttwo"
        );
        assert_eq!(super::trim_message(" \n\t "), "");
        assert_eq!(super::trim_message("\n   hello  \n"), "hello");
        assert_eq!(
            super::trim_message("  /goal ship it\nwith tests"),
            "/goal ship it\nwith tests"
        );
        assert_eq!(
            super::trim_message("  // code\n  b();"),
            "  // code\n  b();"
        );
    }

    fn queued(text: &str) -> QueuedMessage {
        QueuedMessage {
            client_message_id: None,
            revision: 0,
            message_id: crate::ids::QueuedMessageId::new_uuid_v7(),
            text: text.into(),
            attachments: Vec::new(),
            queued_at: Utc::now(),
            steerable: false,
            delivery_unknown: false,
        }
    }

    #[test]
    fn a_queue_page_keeps_whole_messages_under_the_budget() {
        let queue: Vec<QueuedMessage> = (0..QUEUE_PAGE_MESSAGES + 5)
            .map(|index| queued(&format!("message {index}")))
            .collect();
        let page = queue_page(&queue, 0);
        assert_eq!(
            page.len(),
            QUEUE_PAGE_MESSAGES,
            "a page is bounded by count"
        );
        assert_eq!(page[0].message_id, queue[0].message_id);

        let next = queue_page(&queue, page.len());
        assert_eq!(next.len(), 5, "the rest is the next page");
        assert_eq!(next[0].message_id, queue[QUEUE_PAGE_MESSAGES].message_id);
    }

    #[test]
    fn a_queue_page_stops_before_the_byte_budget_and_never_splits_a_message() {
        let big = "x".repeat(QUEUE_PAGE_BYTES / 2);
        let queue = vec![queued(&big), queued(&big), queued("small")];
        let page = queue_page(&queue, 0);
        assert_eq!(
            page.len(),
            1,
            "a second message would put the page over the budget"
        );
        assert_eq!(page[0].text.len(), big.len(), "the text is whole");
        let rest = queue_page(&queue, 1);
        assert_eq!(
            rest.len(),
            2,
            "the next page starts with the second big message, and the small one still fits"
        );
        assert_eq!(rest[0].text.len(), big.len());
        assert_eq!(rest[1].text, "small");
    }

    #[test]
    fn an_oversized_first_message_is_still_returned_whole() {
        let huge = queued(&"y".repeat(QUEUE_PAGE_BYTES + 1024));
        let page = queue_page(std::slice::from_ref(&huge), 0);
        assert_eq!(page.len(), 1);
        assert_eq!(page[0].text.len(), huge.text.len());
    }
}
