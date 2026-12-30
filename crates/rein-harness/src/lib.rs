//! One `Harness` trait, four adapters (ADR-005).
//!
//! Every harness — Claude Code, Codex, OpenCode and Antigravity — is one
//! adapter behind [`Harness`]. The trait normalises the vendor protocols into
//! [`HarnessEvent`] so the daemon's projection and lifecycle never branch on
//! which harness is running. Capabilities are a separate concern (ADR-020).
//!
//! Phase 1a ships the trait, the normalized event vocabulary and a
//! [`FakeHarness`] used by every downstream test. Phase 1b adds the Claude
//! Code adapter ([`ClaudeCodeHarness`]) and the [`HarnessRegistry`] the daemon
//! resolves adapters through. Codex, OpenCode and Antigravity register the
//! same way as their adapters land.

#![deny(missing_docs)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::sync::Arc;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use futures::stream::BoxStream;
use rein_protocol::{
    AgentState, ApprovalDecision, ApprovalKind, ApprovalOption, AttachmentId, HarnessKind,
    RewindMethod, RuntimeMode, SessionRewind, ToolCall, TurnStatus, Usage,
};
use serde::{Deserialize, Serialize};

pub mod account_limits;
pub mod acp;
mod acp_agent;
pub mod acp_providers;
mod admission;
pub mod agent_process;
mod antigravity;
mod attachments;
mod claude_code;
mod codex;
mod command_output;
pub mod commands;
mod context;
pub use context::is_context_overflow;
mod controls;
pub mod extra_dirs;
mod fake;
mod goals;
mod homes;
pub mod image_decode;
pub mod instruction_channel;
mod managed_program;
pub mod models;
pub mod native_transcript;
mod opencode;
mod pi_rpc;
pub use rein_resources as resources;
pub use rein_resources::process_job;
mod progress;
pub use progress::PROGRESS_INTERVAL;
pub mod prompt_suggestions;
pub mod registry;
pub mod sdk;
pub mod setup;
pub mod stats;
mod stop_gate;
#[cfg(test)]
mod test_scripts;
mod tool_summary;
pub mod versions;
mod worker_lines;

pub use controls::{
    CLAUDE_EFFORTS, CODEX_EFFORTS, SessionControls, ThreadControls, runtime_mode_for_acp_mode_id,
    thread_controls,
};

pub use acp_agent::{
    AcpAgentConfigSource, GenericAcpHarness, StaticAcpAgents, is_home_relative_command,
    probe_acp_agent, resolve_acp_command,
};
pub use antigravity::{
    AgyStreamParser, AntigravityHarness, ENV_AGY_MODE, ENV_AGY_PATH, ENV_AGY_TRANSPORT,
    ENV_APP_DATA_DIR, ENV_CLOUD_CODE_ENDPOINT, ENV_GEMINI_API_KEY, ENV_GEMINI_DIR,
    ENV_GEMINI_MODEL, ENV_GOOGLE_GEMINI_BASE_URL, detect_agy,
};
pub use attachments::{AttachmentClass, AttachmentDelivery, media_type, path_line, strategy};
pub use claude_code::{
    ALLOW_SESSION_OPTION, CLAUDE_PARENT_ENV, ClaudeCodeHarness, ClaudeCodeSession,
    ClaudeStreamParser, ENV_ANTHROPIC_AUTH_TOKEN, ENV_ANTHROPIC_BASE_URL, ENV_ANTHROPIC_MODEL,
    ENV_ANTHROPIC_SMALL_FAST_MODEL, ENV_DISABLE_AUTO_MEMORY, ENV_GATEWAY_MODEL_DISCOVERY,
    ENV_MCP_AUTH_TOKEN, ENV_MCP_BEARER_TOKEN, ENV_PERMISSION_MODE, ENV_PERMISSION_PROMPT_TOOL,
    ENV_SYSTEM_PROMPT_SNAPSHOT_OFF, LimitSignal, MIN_SNAPSHOT_OFF_VERSION, TurnReport,
    build_user_frame, detect_claude, detect_limit, parse_reset_time, state_for_tool, tool_paths,
    tool_summary,
};
pub use codex::{
    ApprovalRequest, CodexHarness, CodexParser, CodexSession, ENV_API_KEY_ENV, ENV_BASE_URL,
    ENV_MODEL_PROVIDER, ENV_WIRE_API, approval_from_request, approval_response, build_turn_input,
    codex_history_item, detect_codex,
};
pub use fake::{
    ApprovalFailures, EventInjector, FAKE_CONTEXT_WINDOW, FakeAccountLimits, FakeHarness,
    FakeModels, FakeSession, FakeWorkflows, Gate, HistoryFailure, InterruptCount, McpInjection,
    NativeHistory, RewindSpecs, SendCount, SentPrompts, SessionCount, SessionEfforts,
    SessionInstructions, SessionMcp, SessionModels, SessionSettings, SessionStarts, SettingChange,
    StableInstructionsLog, StartSpec, SteerCount, SuggestionGates, test_spec,
};
pub use goals::NativeGoalReport;
pub use homes::{HomeError, harness_home, home_variable, resolve_directory, resolve_home};
pub use instruction_channel::{InstructionChannelKind, instruction_channel_kind};
pub use managed_program::{HarnessProgram, HiddenValues, ManagedPrograms};
pub use opencode::{
    ENV_CLIPROXY_API_KEY, ENV_CLIPROXY_BASE_URL, ENV_OPENCODE_API_KEY, ENV_OPENCODE_BASE_URL,
    ENV_OPENCODE_MODELS, ENV_OPENCODE_PACKAGE, ENV_OPENCODE_PROVIDER, MINIMUM_OPENCODE_VERSION,
    OpenCodeHarness, OpenCodeParser, OpenCodeSession, config_content_for, detect_opencode,
    provider_config,
};
pub use prompt_suggestions::{PromptSuggestionPolicy, PromptSuggestions};
pub use registry::{HarnessRegistry, builtin_adapters, builtin_adapters_with};

/// The focus of a `/compact` prompt (ADR-245): `Some("")` for a bare
/// `/compact`, `Some(focus)` with one, and `None` for any other text. Codex
/// and OpenCode answer it with their own compaction call instead of a turn;
/// Claude Code takes it as a prompt.
pub fn compact_command(text: &str) -> Option<&str> {
    let rest = text.trim().strip_prefix("/compact")?;
    if !(rest.is_empty() || rest.starts_with(char::is_whitespace)) {
        return None;
    }
    Some(rest.trim())
}

/// How a harness kind drops rewound turns from its own history.
///
/// This is the static capability a thread row advertises before any session
/// exists. A live adapter still answers [`Harness::rewind_method`] itself, and
/// the daemon falls back to a handoff when the adapter cannot keep a native
/// promise (for example because the thread never had a provider session).
pub fn rewind_method(kind: HarnessKind) -> RewindMethod {
    match kind {
        HarnessKind::ClaudeCode | HarnessKind::Codex => RewindMethod::Native,
        HarnessKind::Antigravity | HarnessKind::Acp => RewindMethod::Handoff,
        HarnessKind::Opencode => RewindMethod::Handoff,
    }
}
pub use versions::{
    NpmRegistry, OPENCODE_LEGACY_PACKAGE, OPENCODE_PACKAGE, ProcessUpdateRunner, RegistryClient,
    UpdateCommand, UpdateLine, UpdateRunner, brew_info_command, detect_update_method,
    explain_failure, failure_reason, is_newer, npm_package, parse_brew_info, parse_registry_latest,
    parse_version, pnpm_add_args, pnpm_env, reason_text, registry_package, self_update_args,
    update_command, with_pnpm_version,
};

/// A detected harness installation on this host.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct HarnessInstall {
    /// Absolute path to the executable.
    pub path: PathBuf,
    /// Version reported by the harness, when it reports one.
    pub version: String,
}

/// One attachment handed to a harness.
///
/// Delivery differs per harness (native image blocks, data URLs, `file://` or a
/// path in the prompt); the adapter owns that matrix (ADR-008).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct AttachmentRef {
    /// Content-addressed blob id.
    pub id: AttachmentId,
    /// Absolute path of the blob on the daemon host.
    pub path: PathBuf,
    /// Media type, when known.
    pub media_type: String,
}

/// How far an adapter's own fork of a session reaches.
///
/// A fork must hold exactly the source conversation through the chosen turn.
/// Adapters differ in what they can ask their provider for, so the daemon asks
/// this before it spends a fork.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum NativeFork {
    /// The provider copies its whole saved conversation.
    ///
    /// Only the newest turn of the session can be forked: an earlier turn
    /// would carry every turn after it.
    LatestOnly,
    /// The provider copies its conversation through a named provider turn,
    /// inclusive, so any settled turn can be forked without later work.
    ThroughTurn,
}

/// Everything needed to start one harness session.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct SessionSpec {
    /// Absolute workspace path on the host.
    pub workspace: PathBuf,
    /// Whether the code there is a stranger's, and the person has not said
    /// that its setup may run (ADR-266).
    ///
    /// The project's own configuration of the harness (settings, hooks,
    /// permission rules, plugins, MCP servers, commands, agents, environment)
    /// must then have no effect, while the person's own keeps it. An adapter
    /// that cannot promise that refuses the start with
    /// [`HarnessError::HeldCode`]. Plain instruction files may be read: they
    /// neither run nor allow anything.
    pub foreign: bool,
    /// Model slug.
    pub model: String,
    /// Permission autonomy chosen when the thread was created (or last
    /// changed).
    pub runtime_mode: RuntimeMode,
    /// Reasoning effort in the harness's own vocabulary, when the thread asked
    /// for one.
    pub reasoning_effort: Option<String>,
    /// Whether the thread asked for the harness's fast tier.
    pub fast: bool,
    /// Harness session to resume, when resuming.
    pub resume_id: Option<String>,
    /// Fork `resume_id` into a new native conversation instead of continuing
    /// it in place.
    ///
    /// Only set for a forked thread's first startup, and only where the
    /// adapter advertises [`Harness::native_fork_scope`]. The source session is
    /// read from disk by the harness and is never attached to.
    pub native_fork: bool,
    /// The provider turn the fork copies through, inclusive.
    ///
    /// Set beside `native_fork` for an adapter whose native fork is
    /// [`NativeFork::ThroughTurn`]. It is that provider's own turn id, which
    /// the daemon recorded when the source turn ran, so a fork made after the
    /// source moved on still stops at the chosen turn.
    pub native_fork_turn: Option<String>,
    /// The single rein MCP hub endpoint injected into the session.
    pub mcp_endpoint: Option<String>,
    /// Extra environment variables (never secrets in argv).
    pub env_overrides: BTreeMap<String, String>,
    /// Attachments that must be delivered with the first prompt.
    pub attachments: Vec<AttachmentRef>,
    /// Configured ACP agent instance, for [`HarnessKind::Acp`].
    pub agent_id: Option<String>,
    /// A provider history boundary this start must apply before the first
    /// prompt (a rewind the previous session did not live to apply).
    ///
    /// An adapter whose harness cannot apply the named boundary refuses the
    /// start; the daemon only sets the one its adapter advertised.
    pub rewind: Option<SessionRewind>,
    /// Whether rein ever named a reasoning level on the provider conversation
    /// `resume_id` continues, so a resumed session may still carry it.
    ///
    /// A level the person never touched is left to the harness's own
    /// configuration; an adapter whose harness keeps a named level across
    /// turns (Codex) restores that configuration on a resumed conversation
    /// only when this is set. A fresh session ignores it.
    pub effort_named: bool,
    /// rein's memory block (ADR-087), kept beside the harness's own system
    /// prompt when the harness has such a channel (Claude Code).
    ///
    /// It is untrusted data framed as such, never a command, and an adapter
    /// must not put it in argv: Claude Code reads it from a `0600` temp
    /// file. An adapter without the channel ignores it; the daemon then
    /// sends the block with the first prompt instead.
    pub session_instructions: Option<String>,
    /// The person's instruction layers and rein core, composed by the daemon
    /// (ADR-242), for the harness's own instruction channel.
    ///
    /// Claude Code always gets one and appends it to its system prompt. Any
    /// other adapter gets one only when it carries content or its
    /// conversation already holds one (DL-56), and hands it to its harness's
    /// own channel when the live session has one ([`instruction_channel`],
    /// ADR-244). With `None`, or without a channel, it changes nothing,
    /// answers `false` from
    /// [`HarnessSession::instruction_channel_applied`], and the daemon sends
    /// the block in a user message instead. Never put it in argv.
    pub stable_instructions: Option<StableInstructions>,
    /// The gate for suggested next prompts (ADR-143), when this session may
    /// make them.
    ///
    /// Only Claude Code and Codex read it, and only on a CLI new enough for
    /// it ([`prompt_suggestions::version_supported`]); an older one starts as
    /// before, without suggestions. The adapter asks the gate before each
    /// request it would spend on one.
    pub prompt_suggestions: Option<PromptSuggestions>,
}

/// The composed instruction block for a session (ADR-242).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct StableInstructions {
    /// The block: the person's layers, then rein core.
    pub text: String,
    /// Its fingerprint, which [`HarnessEvent::InstructionsDelivered`] names.
    pub fp: String,
}

/// The daemon's live-secret check for instruction text an adapter is about
/// to send (ADR-244, council A2): answers whether `text` holds a value rein
/// holds now (a secret card, an agent's 1Password value). A block is checked
/// for patterns when it is composed, but a value can be registered after
/// that; an adapter that keeps a block and sends it later (Codex's set due
/// after a compaction, a refused set's re-send in the message, a capacity
/// retry's repeat) asks this at each write and withholds a block it flags.
#[derive(Clone)]
pub struct InstructionGuard(std::sync::Arc<dyn Fn(&str) -> bool + Send + Sync>);

impl InstructionGuard {
    /// A guard over the daemon's check.
    pub fn new(holds_secret: impl Fn(&str) -> bool + Send + Sync + 'static) -> Self {
        Self(std::sync::Arc::new(holds_secret))
    }

    /// Whether `text` holds a live secret now.
    pub fn holds_secret(&self, text: &str) -> bool {
        (self.0)(text)
    }
}

impl std::fmt::Debug for InstructionGuard {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("InstructionGuard")
    }
}

/// A turn-bound private card. Answers are owner-only file paths in question
/// order. The values themselves never enter a harness response.
#[async_trait]
pub trait PrivateQuestions: std::fmt::Debug + Send + Sync {
    /// Closing the cancellation channel withdraws this request.
    async fn ask(
        &self,
        questions: Vec<rein_protocol::SecretRequestField>,
        cancelled: tokio::sync::watch::Receiver<()>,
    ) -> Option<Vec<String>>;
}

/// What a live channel did with a block handed to it mid-session
/// ([`HarnessSession::refresh_instructions`], ADR-244).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum InstructionRefresh {
    /// Nothing: the block is the one the channel holds, the channel cannot
    /// change mid-session, or the change failed and the old block stands.
    Unchanged,
    /// The conversation holds the changed block now (OpenCode's entry was
    /// put again), later than anything rein sent before.
    Delivered,
    /// The channel holds the changed block and sends it with the next turn
    /// that carries a set (Codex). Nothing reached the conversation yet: the
    /// adapter reports [`HarnessEvent::InstructionsDelivered`] when it goes,
    /// and a turn that never carries it (a `/compact`, a start that failed,
    /// a cancelled write, a restart) leaves the earlier delivery standing.
    Staged,
}

/// How a harness took the instruction block (ADR-242).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum InstructionsVia {
    /// Through the harness's own instruction channel.
    Channel,
    /// In a user message.
    Inband,
}

/// One message from the user or daemon to the harness.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct UserInput {
    /// Message text.
    pub text: String,
    /// Attachments to deliver with this message.
    pub attachments: Vec<AttachmentRef>,
}

/// What one accepted prompt became in the provider's own history.
///
/// Claude Code records a uuid for every message; the assistant reply before a
/// prompt is the boundary a truncating resume keeps. Codex records a turn id
/// for every `turn/start`; the first removed turn is what `thread/revert`
/// names. Either can be absent when the adapter does not know it.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct ProviderTurn {
    /// Codex's provider turn id, once the prompt was accepted.
    pub turn_id: Option<String>,
    /// Claude Code's uuid for the assistant message just before the prompt.
    pub last_message_id: Option<String>,
}

/// What produced a [`HarnessEvent::ContextUsage`] reading.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum ContextSource {
    /// A model request that reported its prompt count.
    #[default]
    Request,
    /// The harness compacted the conversation to this size.
    Compaction,
}

/// Normalized harness output.
///
/// Adapters translate their vendor stream into these values; the daemon
/// projects them into [`rein_protocol::Event`] and lifecycle events. Unknown
/// vendor events are dropped, never guessed.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
#[serde(tag = "type", rename_all = "snake_case")]
pub enum HarnessEvent {
    /// The harness accepted the session and reports its resume id.
    SessionStarted {
        /// Harness-native session id used for `--resume`/`--conversation`.
        session_id: String,
    },
    /// The live root conversation changed without starting another process.
    SessionChanged {
        /// The new native resume id. No startup actions are due.
        session_id: String,
    },
    /// A chunk of assistant text.
    TextDelta {
        /// Text to append to the current item.
        text: String,
    },
    /// The provider's own id for the turn it just started.
    ///
    /// Only an adapter whose fork names a provider turn reports this. The
    /// daemon records which provider turn an rein turn became, so a fork made
    /// later can ask the provider to copy only up to that turn.
    NativeTurnId {
        /// The provider's turn id, in its own vocabulary.
        turn_id: String,
    },
    /// A tool call started or changed state.
    ToolCall {
        /// Normalized tool-call state.
        tool_call: ToolCall,
    },
    /// The session's own controls changed without a request from rein (an ACP
    /// agent announced new options, such as other thinking levels).
    ///
    /// The daemon reads [`HarnessSession::controls`] again and publishes what
    /// changed. Adapters whose controls only change on request never send it.
    ControlsChanged,
    /// The agent advertised the slash commands its session takes (an ACP
    /// `available_commands_update`), replacing any earlier list.
    CommandsAdvertised {
        /// Every command, as the composer runs it.
        commands: Vec<rein_protocol::HarnessCommand>,
    },
    /// The agent published a plan, replacing any earlier one.
    Plan {
        /// Every step, in the agent's order.
        entries: Vec<rein_protocol::PlanStep>,
    },
    /// The harness is waiting for a decision.
    ApprovalRequested {
        /// Opaque approval id.
        approval_id: String,
        /// What kind of hand is raised.
        kind: ApprovalKind,
        /// What the harness wants to do.
        prompt: String,
        /// Selectable answers, when the hand is a question.
        options: Vec<ApprovalOption>,
        /// The harness's own subagent that asks, when one does (ADR-155):
        /// the [`rein_protocol::NativeSubagent::task_id`] it was reported
        /// under. `None` is the thread's own agent.
        #[serde(default)]
        native_subagent: Option<String>,
        /// Structured questions, when the agent asked some (ADR-156).
        #[serde(default)]
        questions: Vec<rein_protocol::ApprovalQuestion>,
    },
    /// The harness withdrew an approval it raised before anyone answered it
    /// (a Stop, or the subagent that asked was stopped).
    ///
    /// The daemon takes the card down on every client; an answer sent later
    /// would reach nothing.
    ApprovalWithdrawn {
        /// The id the request was raised under.
        approval_id: String,
    },
    /// A subagent the harness runs by itself started or changed (ADR-155).
    ///
    /// Carries the whole current view; the daemon journals it on the thread
    /// so the Subagents tab can list it, past ones included.
    NativeSubagent {
        /// Current view, boxed so this rare event does not size every other.
        subagent: Box<rein_protocol::NativeSubagent>,
    },
    /// Usage for the current turn or session.
    Usage {
        /// Token and cost accounting.
        usage: Usage,
    },
    /// How much of the model's context the conversation fills now.
    ///
    /// A snapshot, not an increment: each report replaces the last. Sent after
    /// every model request whose counters the harness reports, so the context
    /// meter moves while a turn runs.
    ContextUsage {
        /// Tokens the conversation occupies: the latest request's prompt
        /// (cached input included) plus its reply, or what a compaction left.
        used_tokens: u64,
        /// The model's context window, when the harness reports it.
        window: Option<u64>,
        /// What measured it.
        source: ContextSource,
    },
    /// The provider reported a limit and a reset time.
    LimitHit {
        /// When the limit resets, if known.
        reset_at: Option<DateTime<Utc>>,
        /// Whether the daemon should arm auto-resume.
        auto_resume: bool,
    },
    /// The provider started a turn by itself, with no prompt from rein.
    ///
    /// Claude Code does this when a background task it runs finishes, when a
    /// Monitor reports a line, or when a `ScheduleWakeup` comes due. The
    /// daemon opens a turn for it so its output is shown and its completion
    /// settles like any other turn (ADR-078). Only an adapter that can tell a
    /// provider-started turn apart from late output reports this.
    ProviderTurnStarted,
    /// A turn the provider started by itself ([`Self::ProviderTurnStarted`])
    /// finished.
    ///
    /// Kept apart from [`Self::TurnCompleted`]: a prompt of rein's can be
    /// queued in the provider behind such a turn, and this result must never
    /// settle it.
    ProviderTurnCompleted {
        /// How it ended.
        status: TurnStatus,
        /// Final usage for the turn.
        usage: Usage,
    },
    /// The harness's own background work for this session changed (ADR-078).
    ///
    /// Carries the full current set, not a delta: the daemon replaces what it
    /// held. An adapter that runs no background work never sends it.
    BackgroundWork {
        /// Tasks the harness still runs for the session.
        tasks: Vec<NativeBackgroundTask>,
        /// When the harness will start a turn by itself, when it scheduled one.
        wakeup_at: Option<DateTime<Utc>>,
        /// Scheduled jobs the harness keeps only in its live process (Claude
        /// Code's `CronCreate` and `/loop`, ADR-228). Ending the session ends
        /// them.
        #[serde(default)]
        crons: Vec<NativeCron>,
    },
    /// The harness predicted the person's next message after a completed
    /// turn (ADR-143).
    ///
    /// Only sent by a session whose spec carried
    /// [`SessionSpec::prompt_suggestions`]. The text is already cleaned
    /// ([`prompt_suggestions::clean`]). The daemon offers it only while no
    /// turn runs, and drops it when one starts.
    PromptSuggestion {
        /// The predicted message.
        text: String,
        /// The provider's id of the turn it was predicted after, when the
        /// request ran apart from the turn (Codex's `thread/sample`). The
        /// daemon offers it only if that is still the thread's latest
        /// completed turn, so a late reply never lands on a newer turn.
        /// `None` when the harness writes it in line after the turn it
        /// follows (Claude Code).
        turn_id: Option<String>,
    },
    /// The turn finished.
    TurnCompleted {
        /// How it ended.
        status: TurnStatus,
        /// Final usage for the turn.
        usage: Usage,
    },
    /// The provider answered a steer that [`HarnessSession::steer_tagged`]
    /// left pending (ADR-183).
    ///
    /// Sent before any completion it affects, so the daemon records an
    /// accepted steer inside the turn and puts a declined one back at the
    /// queue front before that turn settles. `accepted: false` is definite:
    /// the provider cancelled or discarded it, or ending the turn reliably
    /// discarded it. OpenCode's persistent inbox needs explicit cancellation.
    SteerReceipt {
        /// The id the daemon passed to `steer_tagged`.
        steer_id: String,
        /// Whether the provider read it into the running turn.
        accepted: bool,
    },
    /// The harness's own goal feature reported a change (ADR-144). Only
    /// Claude Code, whose CLI runs `/goal` itself, sends it.
    Goal {
        /// What changed.
        report: NativeGoalReport,
    },
    /// Something the person should know about the session that is not a
    /// failure, such as running on a reduced fallback transport.
    ///
    /// The daemon shows it as its own row but never marks the turn failed.
    Notice {
        /// What to tell the person.
        message: String,
    },
    /// The harness moved the session to another model by itself (a safeguard's
    /// fallback, a model the organization restricts).
    ///
    /// A report, not a selection: the daemon shows and prices the thread on
    /// it, and never sends it back.
    ModelSwitched {
        /// The model that answers from now on.
        model: String,
    },
    /// The provider is retrying a failed request by itself (ADR-201).
    ///
    /// Not a failure: a retry that succeeds is invisible, so it raises no
    /// row. The daemon shows it on the running turn ("Retrying (2/10)") and
    /// restarts the turn's request window with `delay_ms` added. When the
    /// provider then stays silent for the whole window, the turn fails with
    /// `message`, so a retry that never comes back cannot hold the thread
    /// Working forever.
    ProviderRetry {
        /// What the provider said about the failed attempt.
        message: String,
        /// Which attempt this is, from 1, when the provider counts them.
        #[serde(default)]
        attempt: Option<u32>,
        /// How many attempts the provider makes, when it says.
        #[serde(default)]
        max_attempts: Option<u32>,
        /// How long the provider waits before this attempt, when it says.
        #[serde(default)]
        delay_ms: Option<u64>,
    },
    /// The provider is producing output rein does not show, such as reasoning
    /// (ADR-201).
    ///
    /// Only proof of life for the turn's request window: the daemon records
    /// nothing for it. An adapter sends it at most every
    /// [`PROGRESS_INTERVAL`], for frames that otherwise raise no event.
    Progress,
    /// The provider started (`open`) or finished work it reports no progress
    /// on while it lasts: a reasoning block or item whose text is hidden,
    /// omitted or redacted, or a context compaction (ADR-201).
    ///
    /// Proof of life, like [`HarnessEvent::Progress`]; while it is open the
    /// daemon also holds the turn's request window, as it does while a tool
    /// runs, because the model can think for a long time with nothing on the
    /// wire. A turn's end closes it.
    Reasoning {
        /// Whether such work is now in progress.
        open: bool,
    },
    /// The native conversation this session was started to continue is gone
    /// (ADR-200), and nothing of the current prompt reached a conversation.
    ///
    /// The runtime form of [`HarnessError::ResumeGone`], for an adapter whose
    /// start returns before the harness looks the conversation up: Claude Code
    /// answers a dead `--resume` only after the spawn. Sent before the failure
    /// it explains, so the daemon can retry the turn on a fresh session with
    /// the thread's history instead of settling it failed.
    ResumeGone {
        /// What the harness said.
        message: String,
    },
    /// The provider rejected this conversation's saved history (ADR-200).
    ///
    /// Codex answers `invalid_encrypted_content` for every turn of a thread
    /// whose stored encrypted reasoning it can no longer verify, so resuming
    /// it again cannot work. The turn fails as reported; the daemon drops the
    /// native id and the next turn starts a fresh session with the history.
    NativeHistoryRejected {
        /// What the provider said.
        message: String,
    },
    /// The harness compacted, or is compacting, the conversation in place
    /// (ADR-245).
    ///
    /// `Running` when it starts, then one end: `Completed`, `Failed` or
    /// `Stopped`. An adapter that only sees the end sends the end alone. The
    /// daemon journals a compaction record for it, builds rein's checkpoint
    /// and, once it completes, treats every in-band block the conversation
    /// held as possibly gone (DL-61). The context meter keeps its own
    /// [`ContextSource::Compaction`] reading.
    Compaction {
        /// What started it, as far as the harness said; `Auto` when it did
        /// not (the daemon knows a `/compact` it sent).
        trigger: rein_protocol::CompactionTrigger,
        /// Where it is.
        phase: rein_protocol::CompactionStatus,
        /// Tokens before, when the harness said.
        #[serde(default)]
        pre_tokens: Option<u64>,
        /// Tokens after, when the harness said.
        #[serde(default)]
        post_tokens: Option<u64>,
        /// The harness's own summary, when it showed one and it read as one
        /// (a changed format gives `None`, never a failure).
        #[serde(default)]
        native_summary: Option<rein_protocol::NativeSummary>,
        /// Why it failed, when it did.
        #[serde(default)]
        error: Option<String>,
    },
    /// The adapter delivered an instruction block by itself (ADR-242): its
    /// own channel took it, or it re-sent a refused turn with the block in
    /// the message. The daemon records it for the conversation, so a later
    /// change is sent as a replacement.
    InstructionsDelivered {
        /// The block's fingerprint ([`StableInstructions::fp`]).
        fp: String,
        /// How it went.
        via: InstructionsVia,
    },
    /// A transport, protocol or harness failure.
    ///
    /// This is the ordinary diagnostic row: it is always published as its own
    /// error. A transport that died is reported as [`Self::TransportClosed`]
    /// instead, so the two are never confused.
    Error {
        /// What happened.
        message: String,
        /// Whether a retry is safe.
        retryable: bool,
    },
    /// The session's write transport died under the turn.
    ///
    /// This is the same death the daemon reports when a prompt write fails, so
    /// it is tagged where it is produced (the ACP bridge's writer-error path)
    /// rather than inferred from the session's health afterwards: only these
    /// two reports of one death are collapsed into one row, and any other
    /// diagnostic still gets its own.
    ///
    /// A report without an exit status or stderr yet (the bridge's generic
    /// stdout-close notice) is `retryable: true`; the report that carries the
    /// exit status and the drained stderr is `retryable: false`. A death
    /// reported between turns is held for the first report and published from
    /// the second, so the row is never the generic notice.
    ///
    /// `kind` says which part of the transport died. Only [`Exit`] is the
    /// process-exit report that can carry the provider's reset: a read error is
    /// also `retryable: false`, but it is not the last account of the death.
    ///
    /// [`Exit`]: TransportCloseKind::Exit
    TransportClosed {
        /// What happened.
        message: String,
        /// Whether a retry is safe.
        retryable: bool,
        /// Which end of the transport reported the death.
        kind: TransportCloseKind,
        /// The provider reset the exit report's stderr named, when it named
        /// one.
        ///
        /// Only an [`Exit`](TransportCloseKind::Exit) report can carry this:
        /// the daemon would otherwise have to infer the reset from a document
        /// beside the report, and a death reported without the usual typed
        /// limit notification would silently lose it.
        #[serde(default)]
        reset_at: Option<DateTime<Utc>>,
    },
}

/// One background task a harness runs for a session (ADR-078).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeBackgroundTask {
    /// The harness's own task id.
    pub task_id: String,
    /// What kind of task it is.
    pub kind: rein_protocol::WaitTaskKind,
    /// The harness's description, when it gave one.
    pub label: Option<String>,
}

/// One workflow a harness runs for a session: a coordinator with agents of
/// its own (Claude Code's `Workflow` tool).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NativeWorkflow {
    /// The harness's id for the workflow's coordinator task.
    pub task_id: String,
    /// The tool call that launched it, when the harness named one.
    pub tool_call_id: Option<String>,
    /// The harness's description, when it gave one.
    pub label: Option<String>,
    /// Where it is in its life. A final status stays, so a stop can be
    /// confirmed.
    pub status: rein_protocol::NativeSubagentStatus,
}

/// One scheduled job a harness keeps inside its live process (ADR-228).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct NativeCron {
    /// The harness's job id, or the id of the call that created it when the
    /// harness named none.
    pub job_id: String,
    /// When a one-time job fires. `None` for a recurring job, or a one-time
    /// job whose time could not be read.
    pub fires_at: Option<DateTime<Utc>>,
}

/// Which part of a session's transport reported its death.
///
/// A transport can die in several ways, and one of them is final: only the
/// agent's exit report can still carry its stderr and a provider reset after
/// the stream is already unusable. The others may be followed by that report
/// within the same bounded window.
#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum TransportCloseKind {
    /// The agent's stdout ended (the bridge's generic close notice).
    Eof,
    /// Reading the agent's stdout failed.
    Read,
    /// Writing to the agent failed, timed out, or the writer exited.
    Write,
    /// The agent process exited and was reaped. Its report is the specific
    /// account of the death, with the status and stderr it drained.
    Exit,
}

/// The more specific of two messages that describe one failure of the same
/// kind.
///
/// The agent's stderr is the most specific detail either report can add and it
/// always spans an extra line, so a multi-line message wins; between equally
/// detailed notices the longer one is kept. The adapter and the daemon share
/// this rule so their merged failure rows pick the same text. Only reports of
/// one kind are compared this way: [`merge_transport_detail`] decides between
/// the generic close notice and the exit/status report.
pub fn most_specific_detail(first: String, second: String) -> String {
    let first_lines = first.lines().count();
    let second_lines = second.lines().count();
    match second_lines.cmp(&first_lines) {
        std::cmp::Ordering::Greater => second,
        std::cmp::Ordering::Less => first,
        std::cmp::Ordering::Equal => {
            if second.len() > first.len() {
                second
            } else {
                first
            }
        }
    }
}

/// Names one dead transport's failure row from two reports of it.
///
/// A report that carries the exit status or the drained stderr
/// (`retryable: false`) is always the specific account of the death, even when
/// its text is shorter than the generic stdout-close notice
/// (`retryable: true`); a generic notice that arrives after it adds nothing.
/// Only two reports of the same kind are compared by [`most_specific_detail`].
/// The exit report's own message already appends its stderr when it drained
/// any.
pub fn merge_transport_detail(
    held: String,
    held_retryable: bool,
    message: String,
    retryable: bool,
) -> String {
    match (held_retryable, retryable) {
        (true, false) => message,
        (false, true) => held,
        _ => most_specific_detail(held, message),
    }
}

/// Harness adapter failures.
#[derive(Debug, thiserror::Error)]
pub enum HarnessError {
    /// The executable was not found on this host.
    #[error("{kind:?} is not installed on this host")]
    NotDetected {
        /// Harness that was missing.
        kind: HarnessKind,
    },
    /// The process or transport could not be started.
    #[error("failed to start {harness:?}: {message}")]
    Spawn {
        /// Harness involved.
        harness: HarnessKind,
        /// Underlying failure.
        message: String,
    },
    /// A transport failed after startup.
    #[error("{harness:?} transport failed: {message}")]
    Transport {
        /// Harness involved.
        harness: HarnessKind,
        /// Underlying failure.
        message: String,
    },
    /// The frame never reached the transport, so nothing was delivered.
    ///
    /// A closed writer, a shut-down session or a channel whose writer task has
    /// already exited is a definite pre-write failure: unlike [`Self::Transport`]
    /// it cannot have left the text half-written. The daemon puts a message it
    /// was steering back in the queue instead of treating the delivery as
    /// unknown.
    #[error("{harness:?} did not take the message: {message}")]
    NotSent {
        /// Harness involved.
        harness: HarnessKind,
        /// What closed before the frame was accepted.
        message: String,
    },
    /// The harness refused a prompt because of a provider usage limit.
    ///
    /// Only an adapter that parsed the limit out of its own failure detail
    /// raises this. The daemon arms an auto-resume from this typed signal and
    /// never from an arbitrary error's text, so a transport failure that
    /// merely mentions a limit (an HTTP 413 payload limit, say) stays an
    /// ordinary failed turn.
    ///
    /// The display is the message alone: the adapter already names the harness
    /// and the failure, and the daemon prefixes the limit for the user.
    #[error("{message}")]
    RateLimited {
        /// Harness involved.
        harness: HarnessKind,
        /// The failure detail, exactly as the harness reported it.
        message: String,
        /// The limit the adapter parsed, with its reset when the detail named
        /// one.
        limit: LimitSignal,
        /// The prompt never reached the transport, as with
        /// [`Self::NotSent`]. `false` when it may have.
        unsent: bool,
    },
    /// The provider requires sign-in before it can serve this request.
    /// Starting a fresh conversation would meet the same refusal.
    #[error("{harness:?}: {message}")]
    AuthenticationRequired {
        /// Harness involved.
        harness: HarnessKind,
        /// The agent's explanation.
        message: String,
    },
    /// The vendor protocol did not match what the adapter understands.
    #[error("{harness:?} protocol error: {message}")]
    Protocol {
        /// Harness involved.
        harness: HarnessKind,
        /// What was wrong.
        message: String,
    },
    /// The folder holds a stranger's code, whose configuration this harness
    /// would run or obey, and offers no way to leave out
    /// ([`SessionSpec::foreign`]). Nothing was started.
    #[error(
        "{agent} was not started: it would run the hooks, plugins and MCP servers that this fork's branch brings, and it has no switch to leave them out"
    )]
    HeldCode {
        /// Harness involved.
        harness: HarnessKind,
        /// The agent's name, as the person knows it.
        agent: String,
    },
    /// The harness cannot perform the requested operation.
    #[error("{harness:?} does not support {feature}")]
    Unsupported {
        /// Harness involved.
        harness: HarnessKind,
        /// Requested feature.
        feature: String,
    },
    /// A resumed session cannot prove the permission level it restored.
    ///
    /// A resume or load reply that names no mode catalogue leaves the native
    /// mode unknown, so rein cannot show that the continued conversation runs
    /// no wider than the requested mode. The daemon drops the stored session
    /// and retries the same turn on a fresh one, which applies and checks the
    /// mode itself; this failure only surfaces when that retry cannot happen.
    #[error(
        "{harness:?} cannot confirm the permission level of the resumed session for mode `{mode}`"
    )]
    ResumeUnconfirmed {
        /// Harness involved.
        harness: HarnessKind,
        /// The mode the turn asked for.
        mode: String,
    },
    /// This live session cannot apply a value it accepts, but the next session
    /// start can.
    ///
    /// Unlike [`Self::Unsupported`] the value is valid. The daemon records it,
    /// shows it, and starts a session that really uses it on the next turn
    /// instead of refusing the change. The one case today is an ACP agent's
    /// default-model alias: ACP has no "reset to the agent's default" method
    /// and the catalogue does not name which entry is the default, so a live
    /// session cannot honour the alias while a fresh one can.
    #[error("{harness:?} will apply {feature} on the next session")]
    Deferred {
        /// Harness involved.
        harness: HarnessKind,
        /// The value that is deferred.
        feature: String,
    },
    /// The harness no longer has the native conversation the session was
    /// asked to continue (ADR-200).
    ///
    /// Raised only on the provider's exact evidence, before any prompt reached
    /// a conversation: Codex's "no rollout found", an ACP agent's RPC refusal
    /// of `session/load` or `session/resume`, OpenCode's 404 for the session,
    /// or a Claude transcript that holds no message. A timeout or a dead
    /// transport is never this: the conversation may still be there. The
    /// daemon drops the stored id and retries the same turn once on a fresh
    /// session that carries the thread's history.
    #[error("{harness:?} no longer has this conversation: {message}")]
    ResumeGone {
        /// Harness involved.
        harness: HarnessKind,
        /// What the harness said.
        message: String,
    },
    /// The harness took the approval back before this answer reached it (a
    /// Stop or a shutdown answered it `cancelled` and sent
    /// [`HarnessEvent::ApprovalWithdrawn`]), so nothing was sent.
    ///
    /// The daemon takes the card down instead of offering it again: an answer
    /// can no longer reach the question.
    #[error("{harness:?} withdrew this approval: {message}")]
    Withdrawn {
        /// Harness involved.
        harness: HarnessKind,
        /// Why it was withdrawn.
        message: String,
    },
}

impl HarnessError {
    /// The provider limit this failure carries, when its adapter parsed one.
    ///
    /// This is the daemon's only limit signal from a failed write: an error
    /// that does not carry one is an ordinary failure, whatever its text says.
    pub fn limit(&self) -> Option<&LimitSignal> {
        match self {
            Self::RateLimited { limit, .. } => Some(limit),
            _ => None,
        }
    }

    /// Whether the text is known never to have reached the harness, so it can
    /// be sent again without a risk of delivering it twice.
    pub fn never_sent(&self) -> bool {
        matches!(
            self,
            Self::NotSent { .. } | Self::RateLimited { unsent: true, .. }
        )
    }
}

/// A lock-free view of a session's transport health.
///
/// The daemon's event pump must never wait on a session's own lock: `send` may
/// hold that lock for the length of a harness turn, and an adapter with a
/// bounded event queue would then be unable to deliver the reply `send` waits
/// for. A session that can lose its transport mid-turn publishes that fact here
/// when it happens, so the pump (and the daemon's other non-blocking readers)
/// can see it without locking.
///
/// The first close wins and keeps the reason it was closed for, so a request
/// rejected afterwards names what actually happened (a stdout EOF is not a
/// write failure).
#[derive(Clone, Debug, Default)]
pub struct TransportHealth(std::sync::Arc<std::sync::atomic::AtomicU8>);

/// [`TransportHealth`]'s sentinel for a transport that is still open.
const TRANSPORT_OPEN: u8 = 0;

impl TransportCloseKind {
    /// The byte [`TransportHealth`] stores for this kind.
    const fn code(self) -> u8 {
        match self {
            Self::Eof => 1,
            Self::Read => 2,
            Self::Write => 3,
            Self::Exit => 4,
        }
    }

    /// The kind a stored byte names, if the transport has closed.
    const fn from_code(code: u8) -> Option<Self> {
        match code {
            1 => Some(Self::Eof),
            2 => Some(Self::Read),
            3 => Some(Self::Write),
            4 => Some(Self::Exit),
            _ => None,
        }
    }
}

impl TransportHealth {
    /// A transport that is still healthy.
    pub fn new() -> Self {
        Self::default()
    }

    /// Marks the transport closed. Every later read sees it.
    ///
    /// The reason is the general writer failure; a path that observed a
    /// specific close uses [`Self::close_with`] instead.
    pub fn close(&self) {
        self.close_with(TransportCloseKind::Write);
    }

    /// Marks the transport closed for the reason `kind` observed.
    ///
    /// The first close wins: a later teardown (a shutdown after the reader saw
    /// EOF) must not rewrite the cause that actually ended the transport.
    pub fn close_with(&self, kind: TransportCloseKind) {
        let _ = self.0.compare_exchange(
            TRANSPORT_OPEN,
            kind.code(),
            std::sync::atomic::Ordering::SeqCst,
            std::sync::atomic::Ordering::SeqCst,
        );
    }

    /// Whether the transport has closed.
    pub fn is_closed(&self) -> bool {
        self.0.load(std::sync::atomic::Ordering::SeqCst) != TRANSPORT_OPEN
    }

    /// The close the transport observed, when one was recorded.
    pub fn close_kind(&self) -> Option<TransportCloseKind> {
        TransportCloseKind::from_code(self.0.load(std::sync::atomic::Ordering::SeqCst))
    }
}

/// The control writer, independent of the session's request and settings lock.
/// The daemon fences it against subsequent prompts on the same session.
#[derive(Clone)]
pub struct InterruptHandle(
    Arc<dyn Fn() -> futures::future::BoxFuture<'static, Result<(), HarnessError>> + Send + Sync>,
);

impl InterruptHandle {
    /// Wraps a cancel operation that owns only its transport and turn state.
    pub fn new<F, Fut>(send: F) -> Self
    where
        F: Fn() -> Fut + Send + Sync + 'static,
        Fut: Future<Output = Result<(), HarnessError>> + Send + 'static,
    {
        Self(Arc::new(move || Box::pin(send())))
    }

    /// Sends a cancel. Only the event stream can confirm a terminal state.
    pub async fn interrupt(&self) -> Result<(), HarnessError> {
        (self.0)().await
    }
}

/// What a successful [`HarnessSession::steer_tagged`] means.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SteerWrite {
    /// The provider took the message into the running turn.
    Delivered,
    /// The transport took the message; a [`HarnessEvent::SteerReceipt`] says
    /// later whether the provider read it.
    Pending,
}

/// A running harness session.
#[async_trait]
pub trait HarnessSession: Send {
    /// Which harness this session belongs to.
    ///
    /// The session already knows; the daemon uses it for errors that name the
    /// adapter when a session-level switch is not supported.
    fn kind(&self) -> HarnessKind;

    /// Session-specific steering, including any version or transport gate.
    fn steer_mode(&self) -> rein_protocol::SteerMode {
        capabilities(self.kind()).steer
    }

    /// Seeds a fresh session with attributed historical messages. Only a definite
    /// lack of support may return false and allow the caller to inline the text.
    async fn inject_history(
        &mut self,
        _history: &[(rein_protocol::MessageRole, String)],
    ) -> Result<bool, HarnessError> {
        Ok(false)
    }

    /// Sends a user message to the harness, starting the thread's next turn.
    async fn send(&mut self, input: UserInput) -> Result<(), HarnessError>;

    /// Delivers a message into the turn that is already running.
    ///
    /// Only adapters with a real mid-turn input implement this; the default
    /// refuses, so the daemon never invents steering for a harness that cannot
    /// do it. A successful call does not start a new turn and never queues the
    /// message anywhere else.
    async fn steer(&mut self, input: UserInput) -> Result<(), HarnessError> {
        let _ = input;
        Err(HarnessError::Unsupported {
            harness: self.kind(),
            feature: "steering a running turn".into(),
        })
    }

    /// [`Self::steer`], naming the steer so a later receipt can answer it.
    ///
    /// An adapter whose provider confirms a steer only later (Claude Code's
    /// command lifecycle, OpenCode's inbox) returns [`SteerWrite::Pending`] as
    /// soon as its transport took the message, without waiting for the
    /// receipt, and reports the outcome as [`HarnessEvent::SteerReceipt`]
    /// with this `steer_id`. Every other adapter keeps the default: its
    /// `steer` returning is the receipt.
    async fn steer_tagged(
        &mut self,
        input: UserInput,
        steer_id: &str,
    ) -> Result<SteerWrite, HarnessError> {
        let _ = steer_id;
        self.steer(input).await.map(|()| SteerWrite::Delivered)
    }

    /// A separate cancel path for sessions with a control channel.
    fn interrupt_handle(&self) -> Option<InterruptHandle> {
        None
    }

    /// Interrupts the running turn without killing the session.
    async fn interrupt(&mut self) -> Result<(), HarnessError> {
        let handle = self
            .interrupt_handle()
            .ok_or_else(|| HarnessError::Unsupported {
                harness: self.kind(),
                feature: "interrupt".into(),
            })?;
        handle.interrupt().await
    }

    /// Sends a user message tagged with the prompt id the harness records.
    ///
    /// The daemon tags a turn with its own UUID so a later native rewind can
    /// name the message it drops. Adapters that do not record prompt ids keep
    /// the default, which ignores the tag.
    async fn send_tagged(
        &mut self,
        input: UserInput,
        _prompt_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        self.send(input).await
    }

    /// Whether this live session's harness took its instructions
    /// ([`SessionSpec::stable_instructions`], and the memory block beside
    /// them) through its own channel (ADR-242).
    ///
    /// Answered per session, never per harness kind: the daemon decides
    /// from this alone whether the block must go in a user message. An
    /// adapter that could not hand them over (Claude Code's instructions
    /// file could not be written) starts anyway and answers `false`.
    /// Adapters without a channel keep the default.
    ///
    /// A channel that carries the block with the session's next request
    /// (Codex's `additionalContext` goes with the first turn) answers `true`
    /// from the start, and `false` once the harness refused it (ADR-244).
    fn instruction_channel_applied(&self) -> bool {
        false
    }

    /// Whether the block this session's channel took replaced whatever its
    /// provider conversation held before, so a resumed conversation holds the
    /// launch block too (ADR-244).
    ///
    /// Codex's set says it supersedes the earlier one, OpenCode's entry is
    /// put again and Antigravity's resume value replaces the old one. Claude
    /// Code's resumed conversation replays the system prompt its first
    /// request recorded, so it keeps the default; what replaces that record
    /// for Claude is [`Self::system_prompt_snapshot_off`], and the daemon
    /// reads the two together when it records a launch. Only meaningful
    /// while [`Self::instruction_channel_applied`] is `true`.
    fn instruction_channel_replaces(&self) -> bool {
        false
    }

    /// Whether the launch block reaches the conversation only with the
    /// session's first turn that carries a set, not at the launch itself
    /// (Codex's `additionalContext`, council A5 round 3). The daemon then
    /// records the launch as staged and counts it delivered only when the
    /// adapter reports [`HarnessEvent::InstructionsDelivered`] for the turn
    /// Codex accepted: a `/compact` first, a turn that fails to start or a
    /// restart leave the conversation on what it held before. Only
    /// meaningful while [`Self::instruction_channel_applied`] is `true`.
    fn instruction_channel_staged(&self) -> bool {
        false
    }

    /// Hands the live session the instruction block as it stands now, before
    /// a prompt (ADR-244). A channel that re-sends its block later (Codex's
    /// set after a compaction, or a refused set's re-send in the message)
    /// sends this one, never a block that was since edited, deleted or found
    /// to hold a secret. A channel that can change mid-session puts a
    /// changed block there itself: Codex sends a new set with the next turn,
    /// OpenCode puts the entry again.
    ///
    /// Answers [`InstructionRefresh::Delivered`] when the channel put a
    /// **changed** block in the conversation now, later than anything rein
    /// sent before and saying it supersedes the earlier block; the daemon
    /// then records the conversation as holding it.
    /// [`InstructionRefresh::Staged`] says the channel holds the change but
    /// sends it only with a later turn: the daemon records nothing until the
    /// adapter reports [`HarnessEvent::InstructionsDelivered`] for it.
    /// Adapters whose channel is fixed for the process (Claude Code's append,
    /// an ACP agent's session field) keep the default, and the daemon's
    /// in-message update carries the change.
    async fn refresh_instructions(&mut self, block: &StableInstructions) -> InstructionRefresh {
        let _ = block;
        InstructionRefresh::Unchanged
    }

    /// Bind native private questions to the turn about to start.
    fn private_questions(&mut self, _cards: std::sync::Arc<dyn PrivateQuestions>) {}

    /// Hands the session the daemon's live-secret check (council A2). An
    /// adapter that keeps an instruction block and writes it later asks it at
    /// every write of that block and withholds one it flags; the daemon's
    /// next composition leaves the value out and hands over a clean block.
    /// Adapters that send nothing on their own keep the default.
    fn guard_instructions(&mut self, guard: InstructionGuard) {
        let _ = guard;
    }

    /// Whether this session was asked to resume a provider conversation and
    /// opened a new one instead (a generic ACP agent that can neither load
    /// nor resume starts over). The daemon then treats the conversation as
    /// fresh: nothing the old one was given reaches the new one.
    fn opened_new_conversation(&self) -> bool {
        false
    }

    /// Whether this session was started with Claude Code's
    /// `--system-prompt-snapshot off` (ADR-243), so its conversation runs on
    /// this launch's instructions instead of the ones it first recorded.
    /// Only the Claude adapter answers `true`, and only when asked to
    /// ([`ENV_SYSTEM_PROMPT_SNAPSHOT_OFF`]) on a CLI new enough for it.
    fn system_prompt_snapshot_off(&self) -> bool {
        false
    }

    /// Whether a `/compact` prompt makes this session compact its own
    /// conversation in place, so a prompt the provider refused as too long
    /// can go again on the same session after it (ADR-245, DESIGN §5.1).
    /// Only Claude Code answers `true`; every other adapter recovers from a
    /// full context with a fresh session (ADR-177).
    fn compacts_on_overflow(&self) -> bool {
        false
    }

    /// What the prompt just accepted means to the provider's own history.
    ///
    /// The daemon records this beside the turn so a later rewind can name the
    /// provider's last kept message or turn instead of guessing from a local
    /// prompt index. An adapter that cannot name one keeps the default.
    fn provider_turn(&self) -> ProviderTurn {
        ProviderTurn::default()
    }

    /// Permission mode that approving this specific request can enable
    /// before the write returns, for example when Claude leaves Plan.
    fn approval_mode(&self, _id: &str, _decision: ApprovalDecision) -> Option<RuntimeMode> {
        None
    }

    /// A mode the adapter confirmed restoring inside its last prompt write.
    fn take_restored_mode(&mut self) -> Option<RuntimeMode> {
        None
    }

    /// Answers an approval request raised by the harness.
    ///
    /// `option_id` is the selected [`ApprovalOption`] when the hand is a
    /// question; adapters that only know approve/deny may ignore it.
    async fn respond_approval(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
        option_id: Option<&str>,
    ) -> Result<(), HarnessError>;

    /// Stops one subagent the harness runs by itself (ADR-155), leaving the
    /// rest of the session running.
    ///
    /// `task_id` is the [`rein_protocol::NativeSubagent::task_id`] the
    /// adapter reported. Adapters whose harness has no such control keep the
    /// default.
    async fn stop_native_subagent(&mut self, _task_id: &str) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported {
            harness: self.kind(),
            feature: "stopping one of the harness's own subagents".into(),
        })
    }

    /// The workflows this session's process reported, ended ones included, or
    /// `None` when the harness runs none. A running one is stopped with
    /// [`Self::stop_native_subagent`] and its
    /// [`task_id`](NativeWorkflow::task_id); it has stopped once its status
    /// here says so, not when that request is accepted.
    fn native_workflows(&self) -> Option<Vec<NativeWorkflow>> {
        None
    }

    /// Returns the normalized event stream.
    ///
    /// The stream ends when the session ends. Calling this twice returns an
    /// empty stream, so a session has exactly one consumer.
    fn events(&mut self) -> BoxStream<'static, HarnessEvent>;

    /// Stops the harness process and releases its resources.
    async fn shutdown(&mut self) -> Result<(), HarnessError>;

    /// Whether the transport behind this session is already gone.
    ///
    /// A failed write can kill the transport without the event stream ending,
    /// so the daemon asks this before it detaches the session: the next
    /// message then starts a fresh one instead of writing to a dead pipe.
    /// Callers that must not wait for the session lock read
    /// [`Self::transport_health`] instead.
    fn is_closed(&self) -> bool {
        false
    }

    /// A lock-free view of this session's transport health.
    ///
    /// Adapters whose transport can die asynchronously (the ACP bridge, which
    /// reports a writer failure on its own stream) publish it here. The daemon's
    /// event pump samples this instead of [`Self::is_closed`], so draining an
    /// adapter's events never waits on a `send` that holds the session lock.
    fn transport_health(&self) -> Option<TransportHealth> {
        None
    }

    /// The harness process's id, which on Unix also leads its process group.
    ///
    /// The daemon reads it once, as the session goes live, to attribute
    /// memory and CPU to the thread and to raise the process's OOM score
    /// (ADR-140), and lists the ports this process's descendants listen on as
    /// the thread's dev servers (ADR-158); the process's own ports are the
    /// harness's, not the thread's. Adapters without a process of their own
    /// keep the default.
    fn process_id(&self) -> Option<u32> {
        None
    }

    /// The loopback TCP ports the harness itself serves on, where it knows
    /// them: OpenCode's `opencode serve` port. The daemon never lists them as
    /// a server the agent started, whichever process holds them, so a harness
    /// started through a launcher (`opencode.cmd` → `cmd.exe` → `opencode`)
    /// keeps its own server out of the thread's list, out of the idle
    /// reaper's keep-alive and out of Stop's reach (ADR-203).
    fn own_ports(&self) -> Vec<u16> {
        Vec::new()
    }

    /// The harness-native session id, once the harness reported it.
    ///
    /// Adapters that cannot report one keep the default (`None`); the daemon
    /// then simply cannot resume that session across a restart.
    fn session_id(&self) -> Option<String> {
        None
    }

    /// A hint for the orb/glyph state derived from the harness's own activity.
    ///
    /// The daemon's projection owns the authoritative state; this is the
    /// adapter's best local read (tool names, stream events) and defaults to
    /// [`AgentState::Idle`] for adapters that do not derive one.
    fn agent_state(&self) -> AgentState {
        AgentState::Idle
    }

    /// Fine-grained accounting for the most recent completed turn.
    fn last_turn(&self) -> Option<TurnReport> {
        None
    }

    /// Paths the session's mutating file tools touched, for the diff viewer.
    fn touched_paths(&self) -> Vec<String> {
        Vec::new()
    }

    /// The tail of the harness's stderr, for error surfaces.
    fn stderr_tail(&self) -> String {
        String::new()
    }

    /// Thread settings this live session advertised, when the adapter's
    /// catalogue only exists at runtime.
    ///
    /// `None` means the harness's static [`thread_controls`] are authoritative.
    fn controls(&self) -> Option<SessionControls> {
        None
    }

    /// Switches the live session to `mode`.
    ///
    /// An adapter without an in-place permission switch answers
    /// [`HarnessError::Unsupported`]; the daemon then keeps the change for the
    /// next session start instead of pretending it applied now.
    async fn set_runtime_mode(&mut self, _mode: RuntimeMode) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported {
            harness: self.kind(),
            feature: "switching the permission mode on a live session".into(),
        })
    }

    /// Switches the live session to `model`.
    ///
    /// The next turn runs on it; a conversation already in progress keeps its
    /// history. A valid value this session cannot apply but a fresh one can
    /// (ACP's default-model alias) answers [`HarnessError::Deferred`], which the
    /// daemon records and applies from the next session instead of refusing.
    async fn set_model(&mut self, _model: &str) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported {
            harness: self.kind(),
            feature: "switching the model on a live session".into(),
        })
    }

    /// Switches the live session to `effort` (`None` is the harness default).
    async fn set_reasoning_effort(&mut self, _effort: Option<&str>) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported {
            harness: self.kind(),
            feature: "switching reasoning effort on a live session".into(),
        })
    }

    /// Switches the live session to (or off) the harness's fast tier.
    async fn set_fast(&mut self, _fast: bool) -> Result<(), HarnessError> {
        Err(HarnessError::Unsupported {
            harness: self.kind(),
            feature: "switching the fast tier on a live session".into(),
        })
    }
}

/// One configured adapter instance, resolved at a single instant.
///
/// A thread stores the fingerprint beside its resume id, and the same snapshot
/// is what a start launches. Reading the configuration twice would let an edit
/// between those two steps fingerprint one command line and run another, so the
/// daemon resolves it once and carries this value.
#[derive(Clone)]
pub struct InstanceSnapshot {
    fingerprint: String,
    payload: Arc<dyn std::any::Any + Send + Sync>,
}

impl std::fmt::Debug for InstanceSnapshot {
    fn fmt(&self, formatter: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        formatter
            .debug_struct("InstanceSnapshot")
            .field("fingerprint", &self.fingerprint)
            .finish_non_exhaustive()
    }
}

impl InstanceSnapshot {
    /// Wraps the adapter-owned configuration a snapshot was resolved from.
    pub fn new<T: Send + Sync + 'static>(fingerprint: impl Into<String>, payload: T) -> Self {
        Self {
            fingerprint: fingerprint.into(),
            payload: Arc::new(payload),
        }
    }

    /// The stable fingerprint the daemon stores with the thread's resume id.
    pub fn fingerprint(&self) -> &str {
        &self.fingerprint
    }

    /// The adapter's own configuration, when this snapshot is its kind.
    pub fn payload<T: 'static>(&self) -> Option<&T> {
        self.payload.downcast_ref::<T>()
    }
}

/// What one harness adapter can do beyond the common trait.
///
/// Advertised per harness so the daemon can offer an action only where the
/// adapter really implements it.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct HarnessCapabilities {
    /// How the adapter takes a follow-up, refined by the live session.
    pub steer: rein_protocol::SteerMode,
}

/// What one harness adapter can do beyond the common trait.
///
/// Sessions refine this default after probing the provider.
pub fn capabilities(kind: HarnessKind) -> HarnessCapabilities {
    use rein_protocol::SteerMode;
    HarnessCapabilities {
        steer: match kind {
            HarnessKind::Codex | HarnessKind::ClaudeCode | HarnessKind::Opencode => {
                SteerMode::Native
            }
            HarnessKind::Acp | HarnessKind::Antigravity => SteerMode::Restart,
        },
    }
}

/// What looking for a harness's CLI found.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Detection {
    /// Installed; it reported its version.
    Installed(HarnessInstall),
    /// Not on this host, or no copy of it could report a version.
    Missing,
    /// A copy is on disk but did not answer `--version` in time
    /// ([`versions::VERSION_TIMEOUT`]): it may only be slow, so this is not
    /// "not installed".
    TimedOut,
}

impl Detection {
    /// The install, when one answered.
    pub fn install(self) -> Option<HarnessInstall> {
        match self {
            Self::Installed(install) => Some(install),
            Self::Missing | Self::TimedOut => None,
        }
    }
}

/// A harness adapter.
#[async_trait]
pub trait Harness: Send + Sync {
    /// Which harness this adapter implements.
    fn kind(&self) -> HarnessKind;

    /// Detects an installation on this host.
    fn detect(&self) -> Option<HarnessInstall>;

    /// Like [`Self::detect`], telling a CLI that did not answer
    /// `--version` in time from one that is not there. Adapters whose
    /// detection cannot time out keep this default.
    fn detect_install(&self) -> Detection {
        self.detect()
            .map_or(Detection::Missing, Detection::Installed)
    }

    /// The program an administrator pinned for this harness, when there is
    /// one. [`Self::detect`] then only ever answers that program, and rein
    /// must not install or update it.
    fn managed_program(&self) -> Option<&HarnessProgram> {
        None
    }

    /// Lists the models this harness can run on this host, asking the CLI.
    ///
    /// `install` is what [`Self::detect`] just returned, so a probe never
    /// searches for the binary twice. Every built-in adapter runs a
    /// short-lived child with a hard deadline (see [`models`]); adapters
    /// without a listing keep this default. A configured ACP agent's models
    /// come from its own probe instead (see [`probe_acp_agent`]).
    async fn list_models(
        &self,
        _install: &HarnessInstall,
    ) -> Result<Vec<rein_protocol::HarnessModel>, HarnessError> {
        Err(HarnessError::Unsupported {
            harness: self.kind(),
            feature: "model listing".into(),
        })
    }

    /// Lists the commands and skills this harness offers for a prompt run in
    /// `workspace` (ADR-119), for the composer's `/` menu.
    ///
    /// Only what the harness itself reports or reads is listed (see
    /// [`commands`]). Adapters without a way to say keep this default, an
    /// empty list: the menu then shows none rather than a guessed set.
    async fn list_commands(
        &self,
        _install: &HarnessInstall,
        _workspace: Option<&std::path::Path>,
    ) -> Result<Vec<rein_protocol::HarnessCommand>, HarnessError> {
        Ok(Vec::new())
    }

    /// [`Self::list_commands`], with whether the harness's own CLI has a
    /// `/goal` command (ADR-144).
    ///
    /// That answer comes from the CLI's built-in list alone: a project or
    /// personal command file named `goal` is listed in the menu but is not
    /// the CLI's goal feature, so it never counts. Adapters whose CLI has no
    /// goal feature keep this default.
    async fn list_command_set(
        &self,
        install: &HarnessInstall,
        workspace: Option<&std::path::Path>,
    ) -> Result<commands::CommandSet, HarnessError> {
        Ok(commands::CommandSet {
            commands: self.list_commands(install, workspace).await?,
            native_goal: false,
        })
    }

    /// Reads how much is left on the account this harness's CLI is signed
    /// in to (ADR-064), asking the CLI without a prompt.
    ///
    /// `install` is what [`Self::detect`] just returned. Adapters whose CLI
    /// has no such read keep this default; the daemon leaves them out of the
    /// local account limits.
    async fn read_account_limits(
        &self,
        _install: &HarnessInstall,
    ) -> Result<rein_protocol::AccountLimit, HarnessError> {
        Err(HarnessError::Unsupported {
            harness: self.kind(),
            feature: "account limits".into(),
        })
    }

    /// How this harness drops rewound turns from its own history.
    ///
    /// A native harness truncates the provider conversation; every other
    /// harness starts a fresh session with a bounded handoff of the kept
    /// history (ADR-050). Adapters must not claim a method they cannot honour.
    fn rewind_method(&self) -> RewindMethod {
        RewindMethod::Handoff
    }

    /// Whether this adapter can run the named configured instance.
    ///
    /// Only a multi-instance adapter (the generic ACP harness) has instances;
    /// built-in adapters answer `false` and are selected by kind alone.
    fn has_instance(&self, _instance: &str) -> bool {
        false
    }

    /// The directory one configured instance actually runs in.
    ///
    /// A thread workspace is the default; an adapter whose configuration fixes
    /// the directory overrides it, so the thread row and Files/Changes name the
    /// directory the agent really uses. Built-in adapters run in the thread
    /// workspace and answer `None`.
    fn instance_workspace(&self, _instance: &str, _workspace: &std::path::Path) -> Option<PathBuf> {
        None
    }

    /// Whether one configured instance ignores the thread's workspace because
    /// its directory is fixed (an ACP agent configured with a fixed folder).
    ///
    /// A thread asking for a new worktree cannot give such an agent the new
    /// checkout, so the daemon refuses the request instead of creating a
    /// checkout nothing runs in. Built-in adapters answer `false`.
    fn instance_fixes_workspace(&self, _instance: &str) -> bool {
        false
    }

    /// Resolves one configured instance, for a thread whose workspace is
    /// `workspace`, into the fingerprint a thread stores beside its resume id
    /// and the exact configuration a start must launch.
    ///
    /// Built-in adapters have one command per kind and answer `None`.
    fn resolve_instance(
        &self,
        _instance: &str,
        _workspace: &std::path::Path,
    ) -> Option<InstanceSnapshot> {
        None
    }

    /// A stable fingerprint of the command line behind one configured
    /// instance, for a thread whose workspace is `workspace`.
    ///
    /// The daemon stores it beside a thread's resume id: when the command line
    /// or the effective working directory changes, the old session id names a
    /// conversation the new command never saw, so the next start opens a fresh
    /// session.
    fn instance_fingerprint(&self, instance: &str, workspace: &std::path::Path) -> Option<String> {
        self.resolve_instance(instance, workspace)
            .map(|snapshot| snapshot.fingerprint().to_owned())
    }

    /// How this adapter can fork a named native session into a new one.
    ///
    /// A native fork keeps the provider's own conversation, including tool
    /// work rein never journaled. Adapters without it answer `None`, and a
    /// forked thread then starts from a bounded handoff instead.
    fn native_fork_scope(&self) -> Option<NativeFork> {
        None
    }

    /// Starts (or resumes) a session.
    async fn start_session(
        &self,
        spec: SessionSpec,
    ) -> Result<Box<dyn HarnessSession>, HarnessError>;

    /// Starts a session from configuration resolved earlier.
    ///
    /// The default ignores the snapshot: an adapter with nothing to snapshot
    /// behaves exactly like [`Self::start_session`]. An adapter that offers
    /// [`Self::resolve_instance`] launches the snapshot's configuration so the
    /// fingerprint and the process can never disagree.
    async fn start_session_with(
        &self,
        spec: SessionSpec,
        _snapshot: Option<InstanceSnapshot>,
    ) -> Result<Box<dyn HarnessSession>, HarnessError> {
        self.start_session(spec).await
    }
}

/// Native ids accepted from a running Claude or Pi session. They become
/// command arguments on restart, never paths, prefixes or options.
fn native_session_id(id: &str) -> bool {
    id.len() <= 256
        && id.as_bytes().first().is_some_and(u8::is_ascii_alphanumeric)
        && id
            .bytes()
            .all(|byte| byte.is_ascii_alphanumeric() || matches!(byte, b'-' | b'_'))
}

#[cfg(test)]
mod capability_tests {
    use super::*;

    #[test]
    fn a_compact_command_is_read_with_its_focus_and_nothing_else_is() {
        assert_eq!(compact_command("/compact"), Some(""));
        assert_eq!(
            compact_command("  /compact  keep the plan "),
            Some("keep the plan")
        );
        assert_eq!(compact_command("/compacted"), None);
        assert_eq!(compact_command("please /compact"), None);
    }

    #[test]
    fn steering_distinguishes_native_input_from_restarting() {
        use rein_protocol::SteerMode;
        for kind in [
            HarnessKind::ClaudeCode,
            HarnessKind::Opencode,
            HarnessKind::Codex,
        ] {
            assert_eq!(capabilities(kind).steer, SteerMode::Native);
        }
        for kind in [HarnessKind::Antigravity, HarnessKind::Acp] {
            assert_eq!(capabilities(kind).steer, SteerMode::Restart);
        }
    }
}
