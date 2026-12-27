//! The ACP session runtime shared by every ACP adapter.
//!
//! The Antigravity adapter and the generic local-command adapter differ in
//! how they spawn their child and in a handful of product rules (its fallback
//! transport, login flow and usage-limit parsing). Everything after the
//! handshake is the same protocol work: open or load a session, select a model
//! and mode, stream `session/update` into [`HarnessEvent`]s, answer
//! `session/request_permission`, cancel a prompt, and report a dead transport
//! as one failure row.
//!
//! That shared work lives here, parameterised by [`AcpSessionPolicy`]. An
//! adapter supplies the facts only it knows; it never re-implements the
//! mapping.

use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant};

use async_trait::async_trait;
use base64::Engine as _;
use chrono::{DateTime, Utc};
use futures::stream::{BoxStream, StreamExt};
use rein_protocol::{
    AgentState, ApprovalDecision, ApprovalKind, ApprovalOption, HarnessKind, PlanStep, RuntimeMode,
    ToolCall, ToolCallStatus, TurnStatus, Usage,
};
use serde_json::Value;
use tokio::sync::mpsc;
use tokio_stream::wrappers::ReceiverStream;

use crate::acp::protocol::mode_option;
use crate::acp::rpc_error;
use crate::acp::vendor::{self, AcpVendor, SteerState};
use crate::acp::{
    AcpClient, AcpConfigSnapshot, AcpError, AcpEvent, AcpLocation, AcpMcpServer,
    AcpPermissionOption, AcpPermissionRequest, AcpPermissions, AcpServerInfo, AcpSessionInfo,
    AcpToolCall, AcpToolKind, AcpToolStatus, AcpUpdate, AcpUsage, AgentCapabilities,
    ENV_MCP_STDIO_BRIDGE, PromptContent,
};
use crate::attachments::{self, AttachmentClass, AttachmentDelivery, ImageBudget};
use crate::stop_gate::StopGate;
use crate::{
    AttachmentRef, ENV_MCP_AUTH_TOKEN, ENV_MCP_BEARER_TOKEN, HarnessError, HarnessEvent,
    HarnessSession, LimitSignal, SessionSpec, TransportCloseKind, TransportHealth, TurnReport,
    UserInput, merge_transport_detail, most_specific_detail,
};

const EVENT_CHANNEL_CAPACITY: usize = 512;
const MAX_TEXT_RESOURCE_BYTES: u64 = 2 * 1024 * 1024;
const TOUCHED_PATH_LIMIT: usize = 512;
const TURN_TEXT_LIMIT: usize = 16 * 1024;
/// How many withdrawn approval ids a session remembers, so a late answer to
/// one is told apart from an id the agent never sent.
const WITHDRAWN_LIMIT: usize = 256;
/// How long a Stop or a shutdown waits to hand its withdrawals to a stalled
/// event consumer. A lost one only leaves the card up until the turn settles.
const WITHDRAW_SEND_TIMEOUT: Duration = Duration::from_secs(1);
/// How long a prompt that just lost its transport waits for the supervisor's
/// exit report before it publishes the turn's one failure row.
///
/// stdout can close before the process is reaped and its stderr drained; the
/// short bound lets that report (status, stderr, any rate-limit reset) reach
/// the row without holding a dead turn open.
const DEATH_DETAIL_WAIT: Duration = Duration::from_millis(500);
/// How long a send waits to learn where the agent's own turn log stands
/// (ADR-213). Past it the turn runs without that check.
const OUTCOME_MARK_TIMEOUT: Duration = Duration::from_millis(250);
/// How long a settled `end_turn` waits for the agent's own turn log before
/// it is reported as the agent answered it (ADR-213).
const OUTCOME_READ_TIMEOUT: Duration = Duration::from_secs(1);

/// An adapter's read-only view of the agent's own record of a turn (ADR-213).
///
/// Antigravity answers `session/prompt` with `end_turn` even when the turn
/// died upstream (a network drop, a 502, a quota error); the real outcome is
/// only in its conversation log. Every method fails open: a log that cannot be
/// read leaves the turn exactly as the agent reported it.
#[async_trait]
pub(crate) trait TurnOutcomeLog: Send + Sync {
    /// Where the log stands before a prompt, or `None` when it cannot be read.
    async fn mark(&self) -> Option<i64>;
    /// What the log says about the steps written after `mark`.
    async fn outcome(&self, mark: i64) -> LoggedOutcome;
}

/// What an agent's own turn log says about a turn it ended with `end_turn`
/// (or a `refusal` the adapter reads as a usage limit).
#[derive(Clone, Debug, PartialEq, Eq)]
pub(crate) enum LoggedOutcome {
    /// The log could not be read, or says nothing about this turn.
    Unknown,
    /// The model answered this turn and nothing failed after it.
    Answered,
    /// The turn stopped on a provider usage limit.
    Limited {
        /// What the provider said, cut short.
        message: String,
        /// When the limit resets, when the log says.
        reset_at: Option<DateTime<Utc>>,
    },
    /// The turn failed upstream.
    Failed {
        /// What to tell the person.
        message: String,
        /// Whether sending the same turn again can work.
        retryable: bool,
        /// The provider refused the saved history; the next turn must start a
        /// fresh session (ADR-200).
        history_rejected: bool,
    },
}

/// The ACP facts an adapter supplies.
///
/// The policy is deliberately small: protocol mapping never changes per
/// adapter, only how a death is named and whether a detail is a usage limit.
#[derive(Clone)]
pub(crate) struct AcpSessionPolicy {
    /// Harness kind used in typed errors.
    pub harness: HarnessKind,
    /// Label the exit report uses (`agy exited (...)`, `my-agent exited (...)`).
    pub label: String,
    /// How a failed turn names the agent (`Antigravity stopped the turn: ...`).
    pub failure_label: String,
    /// The one-line prompt when the agent raises a permission hand without a
    /// tool call to describe.
    pub permission_prompt: &'static str,
    /// The adapter's provider-limit parser. `None` means this adapter does not
    /// parse limits; the shared runtime never guesses one from text.
    pub detect_limit: fn(&str, DateTime<Utc>) -> Option<LimitSignal>,
    /// The mode this adapter asks for, given the thread's autonomy and its own
    /// environment overrides.
    pub mode_for: fn(&SessionSpec) -> String,
    /// Whether a requested mode the agent did not advertise is a caller error
    /// (the adapter had an explicit override) instead of a warning.
    pub missing_mode_is_error: fn(&SessionSpec) -> bool,
    /// Where the agent's permission level is read and set.
    pub permissions: AcpPermissions,
    /// Model ids that mean "the agent's own default".
    pub default_models: &'static [&'static str],
    /// How the unknown-model error names the list it prints ("the account
    /// offers" for Antigravity's account-scoped catalogue, "the agent offers"
    /// for a configured command).
    pub model_list_label: &'static str,
    /// Whether every alias except `auto` is matched exactly. Antigravity's
    /// model picker has always been case-sensitive here; a generic agent's
    /// ids are matched loosely.
    pub case_sensitive_default_models: bool,
    /// Whether a stored session id can be replaced by a fresh session when the
    /// agent does not advertise `session/load`. Generic agents start over;
    /// Antigravity keeps its explicit unsupported error.
    pub fresh_without_load: bool,
    /// Whether the v1 `configOptions` catalogue wins over the legacy
    /// `models`/`modes` objects when an agent advertises both.
    ///
    /// The catalogue and the RPC that selects from it belong together: choosing
    /// `configOptions` means selecting with `session/set_config_option`.
    /// Antigravity's account catalogue is the legacy one; a generic agent's v1
    /// options are its own.
    pub config_options_first: bool,
    /// The failure a prompt that ended with `end_turn` but wrote no reply, ran
    /// no tool and raised no hand reports, or `None` to accept such a turn as
    /// completed.
    ///
    /// Antigravity settles `session/prompt` with `end_turn` even when the turn
    /// died on a network drop, a 502 or a quota error; the error only reaches
    /// its own conversation log. An empty turn after a prompt is that failure
    /// far more often than a real empty answer, so it is reported as a
    /// retryable failure instead of a silent "completed".
    pub empty_reply_failure: Option<&'static str>,
    /// The usage limit a `refusal` stop reason means, or `None` to report it
    /// as a failed turn.
    ///
    /// Antigravity maps only its SDK's quota-exhausted stop reason to
    /// `refusal`, so the turn is a quota limit. A logged limit or failure for
    /// the turn says more and wins (ADR-213).
    pub refusal_limit: Option<&'static str>,
}

impl AcpSessionPolicy {
    fn limit(&self, text: &str) -> Option<LimitSignal> {
        (self.detect_limit)(text, Utc::now())
    }

    pub(crate) fn is_default_model(&self, model: &str) -> bool {
        self.default_models.iter().any(|alias| {
            if self.case_sensitive_default_models && !alias.eq_ignore_ascii_case("auto") {
                model == *alias
            } else {
                model.eq_ignore_ascii_case(alias)
            }
        })
    }

    pub(crate) fn stop_message(&self, reason: &str) -> String {
        format!("{} stopped the turn: {}", self.failure_label, reason)
    }

    /// The typed error for a requested model the agent did not offer.
    pub(crate) fn unknown_model(&self, requested: &str, session: &AcpSessionInfo) -> String {
        format!(
            "model `{requested}`; {}: {}",
            self.model_list_label,
            available_models(session)
        )
    }
}

/// One live ACP session.
pub(crate) struct AcpSession {
    client: AcpClient,
    session_id: String,
    events_rx: Option<mpsc::Receiver<HarnessEvent>>,
    bridge: tokio::task::JoinHandle<()>,
    prompt_task: Option<tokio::task::JoinHandle<()>>,
    native_steer: bool,
    // Serialize a second prompt's admission with the previous reply. A
    // single task consumes the replies in wire order under one generation.
    following: Arc<tokio::sync::Mutex<std::collections::VecDeque<crate::acp::PendingPrompt>>>,
    shared: Arc<Mutex<AcpShared>>,
    /// The bridge's event channel, held weakly (like Codex's interrupt handle
    /// holds stdin) so the session never keeps the stream open after the
    /// bridge ends. A Stop or a shutdown withdraws the cards it cancels here.
    events_tx: mpsc::WeakSender<HarnessEvent>,
    prompt_running: Arc<AtomicBool>,
    interrupt_requested: Arc<AtomicBool>,
    stop_gate: Arc<StopGate>,
    /// Keeps the agent in the level the thread runs in.
    mode_guard: Arc<ModeGuard>,
    shutting_down: Arc<AtomicBool>,
    capabilities: AgentCapabilities,
    close_session: bool,
    first_attachments: Vec<AttachmentRef>,
    first_send: bool,
    closed: bool,
    /// What the agent advertised when the session opened.
    info: AcpSessionInfo,
    policy: AcpSessionPolicy,
    /// The agent's own turn log, when the adapter can read it (ADR-213).
    outcome_log: Option<Arc<dyn TurnOutcomeLog>>,
    /// Whether `session/new` or `session/resume` carried the instruction
    /// block in a field the agent advertised (ADR-244).
    instruction_channel: bool,
    /// A stored id the agent could neither load nor resume: this session is
    /// a new conversation, though the daemon asked for the old one.
    opened_new: bool,
    /// How to open an fx session again after a Stop ended its subagents.
    reopen: Option<Arc<vendor_events::Reopen>>,
}

/// A started shared ACP session.
pub(crate) struct StartedAcpSession {
    session: AcpSession,
}

impl StartedAcpSession {
    /// agy can omit agentInfo on initialize. Use its probed CLI version then.
    pub(crate) fn enable_prompt_steering(&mut self, version: &str) {
        if self
            .session
            .client
            .server_info()
            .is_none_or(|info| info.agent_version.is_empty())
        {
            self.session.native_steer =
                crate::opencode::parse_semver(version).is_some_and(|v| v >= (1, 5, 0));
        }
    }

    /// The agent's id for this session.
    pub(crate) fn session_id(&self) -> &str {
        &self.session.session_id
    }

    /// Checks every `end_turn` against the agent's own turn log (ADR-213).
    pub(crate) fn watch_turn_outcome(&mut self, log: Arc<dyn TurnOutcomeLog>) {
        self.session.outcome_log = Some(log);
    }

    /// The live session.
    pub(crate) fn into_session(self) -> Box<dyn HarnessSession> {
        Box::new(self.session)
    }
}

impl AcpSession {
    /// Opens a session over an already spawned client.
    ///
    /// The caller owns the client and must kill it when this returns an error.
    pub(crate) async fn start(
        client: &AcpClient,
        spec: &SessionSpec,
        policy: AcpSessionPolicy,
        workspace: &Path,
    ) -> Result<StartedAcpSession, HarnessError> {
        // An adapter that classified the handshake itself (see [`handshake`])
        // already holds the reply; initializing twice is not allowed.
        let info: AcpServerInfo = match client.server_info() {
            Some(info) => info,
            None => client
                .initialize()
                .await
                .map_err(|error| map_acp_error(error, policy.harness))?,
        };
        if info.protocol_version == 0 {
            return Err(HarnessError::Protocol {
                harness: policy.harness,
                message: "initialize reply did not carry a protocolVersion".into(),
            });
        }
        let native_steer = client.vendor().steers(&info.capabilities)
            || (policy.harness == HarnessKind::Antigravity
                && crate::opencode::parse_semver(&info.agent_version)
                    .is_some_and(|v| v >= (1, 5, 0)));
        let capabilities = info.capabilities.clone();
        let servers = mcp_servers(spec, &capabilities);
        // The instruction block rides `session/new` or `session/resume` when
        // the agent advertises a field for it (ADR-244): Antigravity's
        // `_meta` append, or the ACP `systemPrompt`. Without a block, or
        // without the field, nothing changes.
        let channel = spec.stable_instructions.as_ref().and_then(|block| {
            crate::instruction_channel::acp_session_params(
                policy.harness,
                &capabilities.raw,
                &block.text,
            )
            .map(|params| (block, params))
        });
        let mut extra = channel
            .as_ref()
            .map(|(_, params)| params.clone())
            .unwrap_or_default();
        // The project's other folders, for an agent that takes them (ADR-278).
        let dirs = crate::extra_dirs::acp_params(&spec.env_overrides, &capabilities.raw);
        // What a named agent needs to open the session as the person has it.
        let dirs = {
            let mut dirs = dirs;
            dirs.extend(client.vendor().session_params());
            dirs
        };
        extra.extend(dirs.clone());
        let mut channel_used = false;

        // Whether the agent continued an existing conversation. A load/resume
        // reply can leave out the catalogue, because the agent already knows
        // the selection from the session it is continuing.
        let resumed;
        let session: AcpSessionInfo =
            match spec.resume_id.as_deref().filter(|id| !id.trim().is_empty()) {
                // The block is taken on `session/resume`, which VT-6 checked
                // (a resume value replaces the old one); `session/load` is not
                // known to honour it. An agent that offers both resumes, and
                // the history `load` would replay is discarded anyway.
                Some(session_id) if channel.is_some() && capabilities.supports_resume() => {
                    resumed = true;
                    channel_used = true;
                    client
                        .resume_session_with(session_id, workspace, &servers, &extra)
                        .await
                        .map_err(|error| map_resume_error(error, policy.harness))?
                }
                Some(session_id) if capabilities.supports_load() => {
                    resumed = true;
                    client
                        .load_session_with(session_id, workspace, &servers, &dirs)
                        .await
                        .map_err(|error| map_resume_error(error, policy.harness))?
                }
                // `session/resume` is a different method, not a synonym for
                // `session/load`: an agent that only advertises resume has no
                // load, so replaying an old conversation through `load` would
                // fail. The history is not replayed here; the agent keeps it.
                Some(session_id) if capabilities.supports_resume() => {
                    resumed = true;
                    client
                        .resume_session_with(session_id, workspace, &servers, &dirs)
                        .await
                        .map_err(|error| map_resume_error(error, policy.harness))?
                }
                // A stored id from an agent that can neither load nor resume
                // means the agent changed (or never supported either). Starting
                // over is the only honest option; the new id replaces the old.
                Some(_) if policy.fresh_without_load => {
                    resumed = false;
                    channel_used = channel.is_some();
                    client
                        .new_session_with(workspace, &servers, &extra)
                        .await
                        .map_err(|error| map_acp_error(error, policy.harness))?
                }
                Some(_) => {
                    return Err(HarnessError::Unsupported {
                        harness: policy.harness,
                        feature: "resuming with session/load; this agent does not advertise it"
                            .into(),
                    });
                }
                None => {
                    resumed = false;
                    channel_used = channel.is_some();
                    client
                        .new_session_with(workspace, &servers, &extra)
                        .await
                        .map_err(|error| map_acp_error(error, policy.harness))?
                }
            };
        // Which catalogue a selection RPC understands is adapter policy:
        // Antigravity's legacy `models`/`modes` objects win, a generic agent's
        // v1 `configOptions` do.
        let mut session = if policy.config_options_first {
            session.prefer_config_options()
        } else {
            session
        }
        .with_permissions(policy.permissions);
        let opened_in = session.current_mode_id.clone();
        // An option list the agent announced after its opening reply is newer
        // than that reply.
        fold_config(client, &mut session, None);

        let requested = spec.model.trim();
        if !requested.is_empty() && !policy.is_default_model(requested) {
            select_model(
                client,
                &mut session,
                &policy,
                requested,
                Selection::Start { resumed },
            )
            .await?;
        }

        // A mode the agent announced after its opening reply is the one it
        // runs. An older one is the history a load replays. An agent whose
        // level is fixed at its start can report it in an option rein never
        // writes, so that one is not in `mode_config_id`.
        let mode_in_options = session.mode_config_id.is_some()
            || (policy.permissions.fixed_at_start()
                && mode_option(&session.config_options).is_some());
        if let Some((seq, mode_id)) = client.announced_mode(
            &session.session_id,
            None,
            policy.permissions.announced_as_mode(),
        ) && seq > session.opened_seq
            && (!mode_in_options || seq > session.config_seq)
        {
            session.current_mode_id = Some(mode_id);
        }
        let mut held = HeldMode {
            mode: spec.runtime_mode,
            id: None,
            opened_in: opened_in.clone(),
            config_id: None,
            since: session.opened_seq,
        };

        let wanted_mode = (policy.mode_for)(spec);
        // The same mapping the in-place switch uses: an agent may name its mode
        // `acceptEdits` or `bypassPermissions`, which is still rein's
        // auto-accept-edits / full-access mode. An explicit environment override
        // names an exact id first, so it keeps winning.
        let resolved_mode = session
            .modes
            .iter()
            // rein's own ids mean nothing to an agent with its own control:
            // fx's `auto` is not the full access rein calls `auto`.
            .find(|mode| policy.permissions.is_advertised() && mode.id == wanted_mode)
            .map(|mode| mode.id.clone())
            .or_else(|| {
                policy
                    .permissions
                    .mode_id(spec.runtime_mode, &session.modes)
            });
        if let Some(mode_id) = resolved_mode {
            // An environment override can name another level than the thread's,
            // and that is the one the agent is kept in.
            if let Some(mode) = policy.permissions.runtime_mode(&mode_id) {
                held.mode = mode;
            }
            held.id = Some(mode_id.clone());
            held.config_id = session.mode_config_id.clone();
            if policy.permissions.fixed_at_start() {
                // The process was started in this level. A session that says
                // it runs in another one did not take it.
                if let Some(running) = session
                    .current_mode_id
                    .as_deref()
                    .filter(|running| *running != mode_id)
                {
                    return Err(HarnessError::Unsupported {
                        harness: policy.harness,
                        feature: format!(
                            "{}; the agent was started in it but reports `{running}`. Update the agent",
                            super::permissions::label(spec.runtime_mode)
                        ),
                    });
                }
                session.current_mode_id = Some(mode_id);
            } else if session.current_mode_id.as_deref() != Some(mode_id.as_str()) {
                let (seq, config) = mode_guard::write_mode(
                    client,
                    &session.session_id,
                    policy.permissions,
                    session.mode_config_id.as_deref(),
                    &mode_id,
                )
                .await
                .map_err(|error| map_acp_error(error, policy.harness))?;
                held.since = seq;
                session.current_mode_id = Some(mode_id);
                fold_config(client, &mut session, config);
            }
        } else if resumed && session.modes.is_empty() {
            // The reply carried no modes: the agent kept whatever native mode
            // the session was already in. rein cannot confirm that mode is
            // compatible with what this turn asked for, and it may be wider
            // than the outside grant that caused the turn. Fail closed rather
            // than run a resumed agent at an unknown permission level. Full
            // access is the one request no native mode can exceed.
            if spec.runtime_mode != RuntimeMode::FullAccess {
                return Err(HarnessError::ResumeUnconfirmed {
                    harness: policy.harness,
                    mode: wanted_mode,
                });
            }
            tracing::debug!(
                target: "rein_harness::acp",
                harness = ?policy.harness,
                "the resumed session advertised no modes; full access cannot be exceeded"
            );
        } else if !session.modes.is_empty()
            || spec.runtime_mode != RuntimeMode::ApprovalRequired
            || !policy.permissions.is_advertised()
            || (policy.missing_mode_is_error)(spec)
        {
            // The agent named modes and none of them is this one, or it named
            // none at all: say so instead of warning and starting in a mode the
            // thread did not ask for. With no catalogue only "approval
            // required" is honest, because it asks for no mode change at all.
            if !policy.permissions.is_advertised() {
                return Err(HarnessError::Unsupported {
                    harness: policy.harness,
                    feature: format!(
                        "{} with {}; {}",
                        super::permissions::label(spec.runtime_mode),
                        policy.failure_label,
                        policy.permissions.offered(&session.modes)
                    ),
                });
            }
            let offered = if session.modes.is_empty() {
                "the agent advertised no mode catalogue".to_string()
            } else {
                format!(
                    "the agent offers: {}",
                    session
                        .modes
                        .iter()
                        .map(|mode| mode.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                )
            };
            return Err(HarnessError::Unsupported {
                harness: policy.harness,
                feature: format!("mode `{wanted_mode}`; {offered}"),
            });
        } else if let Some(running) = session.current_mode_id.as_deref().filter(|running| {
            // A name rein cannot read is only what the agent always said it
            // runs in, unless the agent changed to it since.
            policy.permissions.exceeds(running, spec.runtime_mode)
                && (policy.permissions.runtime_mode(running).is_some()
                    || opened_in.as_deref() != Some(*running))
        }) {
            return Err(HarnessError::Unsupported {
                harness: policy.harness,
                feature: format!(
                    "{}; the agent runs in `{running}` and offers no way to change it",
                    super::permissions::label(spec.runtime_mode)
                ),
            });
        } else {
            tracing::warn!(
                target: "rein_harness::acp",
                harness = ?policy.harness,
                mode = %wanted_mode,
                "the agent did not offer a mode catalogue; keeping its current mode"
            );
        }

        // A thread that asked for an effort must get it or be refused; an
        // agent with no effort option cannot honour one. The levels are the
        // ones on offer now: the model switch above, or an announcement the
        // agent sent before a legacy `set_model` reply, can have changed them.
        fold_config(client, &mut session, None);
        if let Some(requested) = spec
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|effort| !effort.is_empty())
        {
            let Some(config_id) = session.effort_config_id.as_deref() else {
                return Err(HarnessError::Unsupported {
                    harness: policy.harness,
                    feature: format!(
                        "reasoning effort `{requested}`; the agent exposes no effort option"
                    ),
                });
            };
            let Some((value, wire)) = session.resolve_effort(requested) else {
                return Err(HarnessError::Unsupported {
                    harness: policy.harness,
                    feature: format!(
                        "reasoning effort `{requested}`; the agent offers: {}",
                        session.efforts.join(", ")
                    ),
                });
            };
            let config_id = config_id.to_string();
            let config = client
                .set_config_option(&session.session_id, &config_id, &wire)
                .await
                .map_err(|error| map_acp_error(error, policy.harness))?;
            session.current_effort = Some(value);
            fold_config(client, &mut session, config);
        }

        let events = client.take_events().ok_or(HarnessError::Protocol {
            harness: policy.harness,
            message: "the ACP event stream was already consumed".into(),
        })?;
        let (events_tx, events_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        lock(&shared).vendor.full_access = spec.runtime_mode == RuntimeMode::FullAccess;
        let reopen = (client.vendor() == AcpVendor::Fx
            && capabilities.close_session
            && capabilities.supports_resume())
        .then(|| {
            Arc::new(vendor_events::Reopen {
                workspace: workspace.to_path_buf(),
                servers,
                params: dirs,
            })
        });
        let prompt_running = Arc::new(AtomicBool::new(false));
        let interrupt_requested = Arc::new(AtomicBool::new(false));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let stop_gate: Arc<StopGate> = Arc::default();
        let mode_guard = Arc::new(ModeGuard::new(
            TurnStopper {
                client: client.clone(),
                session_id: session.session_id.clone(),
                prompt_running: prompt_running.clone(),
                interrupt_requested: interrupt_requested.clone(),
                stop_gate: stop_gate.clone(),
                shared: shared.clone(),
                events: events_tx.downgrade(),
            },
            policy.clone(),
            held,
        ));
        let bridge = spawn_event_bridge(
            client.clone(),
            events,
            events_tx.clone(),
            shared.clone(),
            shutting_down.clone(),
            policy.clone(),
            Some(mode_guard.clone()),
        );

        events_tx
            .send(HarnessEvent::SessionStarted {
                session_id: session.session_id.clone(),
            })
            .await
            .map_err(|_| HarnessError::Transport {
                harness: policy.harness,
                message: "the harness event channel closed during startup".into(),
            })?;
        if let Some((block, _)) = channel.as_ref().filter(|_| channel_used) {
            let _ = events_tx
                .send(HarnessEvent::InstructionsDelivered {
                    fp: block.fp.clone(),
                    via: crate::InstructionsVia::Channel,
                })
                .await;
        }

        Ok(StartedAcpSession {
            session: Self {
                client: client.clone(),
                session_id: session.session_id.clone(),
                events_rx: Some(events_rx),
                bridge,
                prompt_task: None,
                native_steer,
                following: Default::default(),
                shared,
                events_tx: events_tx.downgrade(),
                prompt_running,
                interrupt_requested,
                stop_gate,
                mode_guard,
                shutting_down,
                capabilities,
                close_session: info.capabilities.close_session,
                first_attachments: spec.attachments.clone(),
                first_send: true,
                closed: false,
                info: session,
                policy,
                outcome_log: None,
                instruction_channel: channel_used,
                reopen,
                opened_new: !resumed
                    && spec
                        .resume_id
                        .as_deref()
                        .is_some_and(|id| !id.trim().is_empty()),
            },
        })
    }

    fn set_state(&self, state: AgentState) {
        lock(&self.shared).state = state;
    }

    /// Steers Kiro or fx, which say later when they read the message
    /// ([`HarnessEvent::SteerReceipt`]).
    async fn steer_vendor(
        &mut self,
        input: UserInput,
        steer_id: &str,
    ) -> Result<crate::SteerWrite, HarnessError> {
        let harness = self.policy.harness;
        let not_sent = |message: &str| HarnessError::NotSent {
            harness,
            message: message.into(),
        };
        let content = build_prompt(&input.text, &input.attachments, &self.capabilities, harness)?;
        let Some(text) = vendor_events::steer_text(&content) else {
            return Err(not_sent("the agent takes only text into a running turn"));
        };
        // Held while fx's prompt is sent, so the turn's end sees it.
        let mut following = self.following.lock().await;
        let generation = self.client.prompt_generation();
        let can_steer = self.native_steer
            && self.prompt_running.load(Ordering::SeqCst)
            && !self.interrupt_requested.load(Ordering::SeqCst)
            && lock(&self.shared).pending.is_empty();
        if !can_steer {
            return Err(not_sent("the agent cannot read another message now"));
        }
        let native = if self.client.vendor() == AcpVendor::Fx {
            if text.len() > super::fx::MAX_STEER_BYTES {
                return Err(not_sent("the message is too long for a running turn"));
            }
            let next = self
                .client
                .start_prompt_with(&self.session_id, &content, Some(super::fx::steer_meta()))
                .await
                .map_err(|error| map_acp_error(error, harness))?;
            let native = next.request_key().to_owned();
            following.push_back(next);
            native
        } else {
            drop(following);
            // Kiro can lose a steer, like a cancel, sent before it started.
            if !vendor_events::prompt_started(&self.client, &self.shared, &self.prompt_running)
                .await
            {
                return Err(not_sent("the turn ended before the message was sent"));
            }
            if self.interrupt_requested.load(Ordering::SeqCst)
                || self.client.prompt_generation() != generation
                || !lock(&self.shared).pending.is_empty()
            {
                return Err(not_sent("the agent cannot read another message now"));
            }
            match self.client.steer_kiro(&self.session_id, &text).await {
                Ok(Some(native)) => native,
                Ok(None) => return Err(not_sent("Kiro did not queue the message")),
                Err(AcpError::Rpc { message, .. }) => return Err(not_sent(&message)),
                Err(error) => return Err(map_acp_error(error, harness)),
            }
        };
        let registered = lock(&self.shared)
            .vendor
            .steers
            .register(native, steer_id, generation);
        match registered {
            SteerState::Pending => Ok(crate::SteerWrite::Pending),
            SteerState::Read => Ok(crate::SteerWrite::Delivered),
            SteerState::TurnOver => Err(not_sent("the turn ended before the agent read it")),
        }
    }

    /// Folds what the agent announced since the last fold (and `reply`, a
    /// `session/set_config_option` answer), so a selection is checked against
    /// what the agent offers now.
    fn fold_config(&mut self, reply: Option<AcpConfigSnapshot>) {
        fold_config(&self.client, &mut self.info, reply);
    }
}

/// Folds `reply` and the newest `config_option_update`, in the order the agent
/// wrote them: each is a full list, so the newer frame's list is the truth and
/// an older one is never applied over it.
fn fold_config(client: &AcpClient, session: &mut AcpSessionInfo, reply: Option<AcpConfigSnapshot>) {
    if let Some(reply) = reply {
        session.apply_config_at(reply.seq, reply.config);
    }
    if let Some(update) = client.latest_config_update(&session.session_id) {
        session.apply_config_at(update.seq, update.config);
    }
}

/// When a model is selected.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Selection {
    /// While the session opens; `resumed` when it continues a conversation.
    Start { resumed: bool },
    /// On a session that is already open.
    Live,
}

/// Switches the session to the model `requested` names.
async fn select_model(
    client: &AcpClient,
    session: &mut AcpSessionInfo,
    policy: &AcpSessionPolicy,
    requested: &str,
    when: Selection,
) -> Result<(), HarnessError> {
    // A resumed model may still run after it disappears from the picker.
    // Trust only the exact id of the restored model, never a new selection.
    // It is compared as rein stores it: an fx id also names the provider.
    if when == (Selection::Start { resumed: true })
        && session.current_model_id.as_deref().is_some_and(|model| {
            client.vendor().shown_model(&session.config_options, model) == requested
        })
    {
        return Ok(());
    }
    let request = vendor::prepare_model(client, session, requested)
        .await
        .map_err(|error| map_acp_error(error, policy.harness))?;
    let selected = write_model(client, session, policy, requested, &request, when).await;
    if selected.is_err() {
        vendor::undo_model(client, session, request).await;
    }
    selected
}

async fn write_model(
    client: &AcpClient,
    session: &mut AcpSessionInfo,
    policy: &AcpSessionPolicy,
    requested: &str,
    request: &vendor::ModelRequest,
    when: Selection,
) -> Result<(), HarnessError> {
    // A resumed session already has the thread's model. When the reply names
    // no catalogue there is nothing to validate it against, so the saved
    // selection is kept and the prompt is sent; failing here would turn a
    // silent resume into a dead thread.
    if request.unlisted
        || (session.models.is_empty() && when == (Selection::Start { resumed: true }))
    {
        return Ok(());
    }
    let Some(model_id) = session.resolve_model(&request.model) else {
        return Err(HarnessError::Unsupported {
            harness: policy.harness,
            feature: policy.unknown_model(requested, session),
        });
    };
    if when != Selection::Live && session.current_model_id.as_deref() == Some(model_id.as_str()) {
        return Ok(());
    }
    let config = match session.model_config_id.as_deref() {
        Some(config_id) => {
            client
                .set_config_option(&session.session_id, config_id, &model_id)
                .await
        }
        None => client
            .set_model(&session.session_id, &model_id)
            .await
            .map(|()| None),
    }
    .map_err(|error| map_acp_error(error, policy.harness))?;
    // The selection succeeded: the session now runs this model, so its
    // controls must name it rather than the model the agent restored on
    // resume.
    session.current_model_id = Some(model_id.clone());
    // The new model can offer other thinking levels; an effort is checked
    // against these.
    fold_config(client, session, config);
    vendor::settle_model(client, session, &model_id).await;
    Ok(())
}

fn available_models(session: &AcpSessionInfo) -> String {
    session
        .models
        .iter()
        .map(|model| model.model_id.as_str())
        .collect::<Vec<_>>()
        .join(", ")
}

/// The ACP mode a thread's autonomy maps to by default.
pub(crate) fn default_mode(spec: &SessionSpec) -> String {
    mode_id_for(spec.runtime_mode).to_string()
}

/// The ACP mode id rein's permission mode asks for.
pub(crate) fn mode_id_for(mode: RuntimeMode) -> &'static str {
    match mode {
        RuntimeMode::ApprovalRequired => "default",
        RuntimeMode::AutoAcceptEdits => "accept-edits",
        RuntimeMode::Plan => "plan",
        RuntimeMode::FullAccess => "auto",
    }
}

/// Maps an advertised ACP mode id onto rein's permission modes.
///
/// An id rein has no label for is not guessed: it is simply not offered.
pub(crate) fn runtime_mode_for_id(id: &str) -> Option<RuntimeMode> {
    crate::controls::runtime_mode_for_acp_mode_id(id)
}

fn mcp_servers(spec: &SessionSpec, capabilities: &AgentCapabilities) -> Vec<AcpMcpServer> {
    let Some(endpoint) = spec
        .mcp_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|endpoint| !endpoint.is_empty())
    else {
        return Vec::new();
    };
    let token = spec
        .env_overrides
        .get(ENV_MCP_AUTH_TOKEN)
        .or_else(|| spec.env_overrides.get(ENV_MCP_BEARER_TOKEN))
        .map(String::as_str);
    if capabilities.supports_http_mcp() {
        return vec![AcpMcpServer::hub_http(endpoint, token)];
    }
    let bridge = spec
        .env_overrides
        .get(ENV_MCP_STDIO_BRIDGE)
        .map(String::as_str);
    vec![AcpMcpServer::hub_stdio(endpoint, bridge)]
}

/// Maps a failed `session/load` or `session/resume` (ADR-200).
///
/// The agent answering the request with a JSON-RPC error is its own word that
/// it cannot continue this conversation (an upgrade or a profile reset lost
/// it, or it was made under another project path): that is
/// [`HarnessError::ResumeGone`], and the daemon continues the thread on a
/// fresh session with its history. A refusal for missing sign-in or a used-up
/// quota is not about the conversation, so it keeps its ordinary mapping, and
/// so do a timeout and a dead transport: the conversation may still be there on
/// the next try.
pub(crate) fn map_resume_error(error: AcpError, harness: HarnessKind) -> HarnessError {
    match error {
        // The SDK bridge can distinguish a session that is busy or unavailable
        // from one the provider has actually lost. Keep the provider's reason.
        AcpError::Rpc {
            data: Some(ref data),
            ..
        } if data.get("reinKeepConversation").and_then(Value::as_bool) == Some(true) => {
            map_acp_error(error, harness)
        }
        AcpError::Rpc {
            code,
            message,
            reason,
            ..
        } if code != rpc_error::AUTH_REQUIRED && !rpc_error::is_quota(code) => {
            HarnessError::ResumeGone {
                harness,
                message: agent_error(code, &message, &reason),
            }
        }
        other => map_acp_error(other, harness),
    }
}

fn agent_error(code: i64, message: &str, reason: &Option<String>) -> String {
    let reason = rpc_error::after_message(reason);
    format!("agent error {code}: {message}{reason}")
}

/// Maps one client error to the adapter's typed error.
///
/// No prompt was written by a request that ends here, so a typed quota refusal
/// is one the daemon can send again after the reset.
pub(crate) fn map_acp_error(error: AcpError, harness: HarnessKind) -> HarnessError {
    if let Some(limit) = rpc_error::quota_limit(&error) {
        return HarnessError::RateLimited {
            harness,
            message: limit.message.clone(),
            limit,
            unsent: true,
        };
    }
    match error {
        AcpError::Spawn { message, .. } => HarnessError::Spawn { harness, message },
        AcpError::Closed { message, .. } => HarnessError::Transport { harness, message },
        AcpError::Protocol { message } => HarnessError::Protocol { harness, message },
        AcpError::Rpc {
            code: rpc_error::AUTH_REQUIRED,
            message,
            reason,
            ..
        } => HarnessError::AuthenticationRequired {
            harness,
            message: agent_error(rpc_error::AUTH_REQUIRED, &message, &reason),
        },
        AcpError::Rpc {
            code,
            message,
            reason,
            ..
        } => HarnessError::Protocol {
            harness,
            message: agent_error(code, &message, &reason),
        },
        AcpError::Timeout { method, seconds } => HarnessError::Transport {
            harness,
            message: format!("`{method}` timed out after {seconds}s"),
        },
        AcpError::Cancelled { method } => HarnessError::Transport {
            harness,
            message: format!("`{method}` was cancelled"),
        },
        AcpError::OutsideWorkspace { path } => HarnessError::Protocol {
            harness,
            message: format!("agent requested a path outside the workspace: {path}"),
        },
        AcpError::Unsupported { feature } => HarnessError::Unsupported { harness, feature },
    }
}

#[async_trait]
impl HarnessSession for AcpSession {
    fn instruction_channel_applied(&self) -> bool {
        self.instruction_channel
    }

    fn instruction_channel_replaces(&self) -> bool {
        // Taken on new and resume alike; a resume value replaces the old one.
        self.instruction_channel
    }

    fn opened_new_conversation(&self) -> bool {
        self.opened_new
    }

    fn steer_mode(&self) -> rein_protocol::SteerMode {
        if self.native_steer {
            rein_protocol::SteerMode::Native
        } else {
            rein_protocol::SteerMode::Restart
        }
    }

    async fn steer_tagged(
        &mut self,
        input: UserInput,
        steer_id: &str,
    ) -> Result<crate::SteerWrite, HarnessError> {
        if self.client.vendor().has_shared_frames() {
            return self
                .steer(input)
                .await
                .map(|()| crate::SteerWrite::Delivered);
        }
        self.steer_vendor(input, steer_id).await
    }

    async fn steer(&mut self, input: UserInput) -> Result<(), HarnessError> {
        if !self.client.vendor().has_shared_frames() {
            let tag = rein_protocol::QueuedMessageId::new_uuid_v7();
            return self.steer_vendor(input, tag.as_str()).await.map(|_| ());
        }
        let harness = self.policy.harness;
        let UserInput { text, attachments } = input;
        let capabilities = self.capabilities.clone();
        let content = attachments::build_off_thread(harness, attachments, move |attachments| {
            build_prompt(&text, attachments, &capabilities, harness)
        })
        .await?;
        let mut following = self.following.lock().await;
        let refused = || HarnessError::NotSent {
            harness,
            message: "the agent cannot read another prompt now".into(),
        };
        if !self.native_steer
            || !self.prompt_running.load(Ordering::SeqCst)
            || !lock(&self.shared).pending.is_empty()
        {
            return Err(refused());
        }
        let next = self
            .stop_gate
            .write(
                &self.interrupt_requested,
                self.client.start_prompt(&self.session_id, &content),
            )
            .await
            .ok_or_else(refused)?
            .map_err(|e| map_acp_error(e, harness))?;
        following.push_back(next);
        Ok(())
    }

    fn process_id(&self) -> Option<u32> {
        self.client.pid()
    }

    fn kind(&self) -> HarnessKind {
        self.policy.harness
    }

    fn controls(&self) -> Option<crate::SessionControls> {
        // An option list the agent announced after the last fold is read from
        // a copy: `controls` cannot mutate, and the next `set_*` folds it for
        // real.
        let folded;
        let info = match self.client.latest_config_update(&self.session_id) {
            Some(update) if update.seq > self.info.config_seq => {
                let mut copy = self.info.clone();
                copy.apply_config_at(update.seq, update.config);
                folded = copy;
                &folded
            }
            _ => &self.info,
        };
        let modes = info
            .modes
            .iter()
            .filter_map(|mode| self.policy.permissions.runtime_mode(&mode.id))
            .collect::<Vec<_>>();
        let vendor = self.client.vendor();
        let shown_model = |model: &str| vendor.shown_model(&info.config_options, model);
        Some(crate::SessionControls {
            modes,
            // fx advertises one provider at a time. Let the picker use the
            // combined probe list and validate against the selected provider
            // in set_model, after switching to it.
            models: (!info.models.is_empty()
                && !(vendor == AcpVendor::Fx
                    && super::fx::providers(&info.config_options).len() > 1))
                .then(|| {
                    info.models
                        .iter()
                        .map(|model| shown_model(&model.model_id))
                        .collect()
                }),
            current_model: info.current_model_id.as_deref().map(shown_model),
            default_models: self
                .policy
                .default_models
                .iter()
                .map(|alias| (*alias).to_string())
                .collect(),
            efforts: info.efforts.clone(),
            fast: None,
            // An ACP agent's handshake names models, not their service tiers.
            fast_by_model: Default::default(),
            switch_mode: true,
            switch_model: true,
            // Attempt an effort switch even when the agent advertised no
            // option: the daemon must refuse that request, not defer a change
            // the next start cannot honour either.
            switch_effort: true,
            switch_fast: false,
            // The option list this snapshot describes, in the agent's order.
            version: info.config_seq,
            resumes: self.capabilities.supports_load() || self.capabilities.supports_resume(),
        })
    }

    async fn set_runtime_mode(&mut self, mode: RuntimeMode) -> Result<(), HarnessError> {
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::Transport {
                harness: self.policy.harness,
                message: "session is shut down".into(),
            });
        }
        self.fold_config(None);
        let Some(mode_id) = self.policy.permissions.mode_id(mode, &self.info.modes) else {
            return Err(HarnessError::Unsupported {
                harness: self.policy.harness,
                feature: format!(
                    "mode `{}`; the agent offers: {}",
                    mode_id_for(mode),
                    self.info
                        .modes
                        .iter()
                        .map(|mode| mode.id.as_str())
                        .collect::<Vec<_>>()
                        .join(", ")
                ),
            });
        };
        if self.policy.permissions.fixed_at_start() {
            // What the process was started in. What it reports since can be a
            // change of its own, which the guard answers and nobody chose.
            if self.mode_guard.held_mode() == mode {
                return Ok(());
            }
            // The next session starts the process in the new level.
            return Err(HarnessError::Deferred {
                harness: self.policy.harness,
                feature: format!(
                    "{} is set when the agent starts",
                    super::permissions::label(mode)
                ),
            });
        }
        let guard = Arc::clone(&self.mode_guard);
        let switching = guard.switching().await;
        // Stricter at once, looser only when the agent agreed.
        let had_full_access = std::mem::take(&mut lock(&self.shared).vendor.full_access);
        let result = mode_guard::write_mode(
            &self.client,
            &self.session_id,
            self.policy.permissions,
            self.info.mode_config_id.as_deref(),
            &mode_id,
        )
        .await;
        lock(&self.shared).vendor.full_access = match &result {
            Ok(_) => mode == RuntimeMode::FullAccess,
            Err(_) => had_full_access,
        };
        let (seq, config) = match result {
            Ok(reply) => reply,
            Err(error) => {
                drop(switching);
                guard.check();
                return Err(map_acp_error(error, self.policy.harness));
            }
        };
        guard.hold(HeldMode {
            mode,
            id: Some(mode_id.clone()),
            opened_in: None,
            config_id: self.info.mode_config_id.clone(),
            since: seq,
        });
        drop(switching);
        self.info.current_mode_id = Some(mode_id);
        self.fold_config(config);
        // Announced while the switch was being written, but after its answer.
        guard.check();
        Ok(())
    }

    async fn set_model(&mut self, model: &str) -> Result<(), HarnessError> {
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::Transport {
                harness: self.policy.harness,
                message: "session is shut down".into(),
            });
        }
        let model = model.trim();
        // ACP has no "reset to default" method and the catalogue does not name
        // which entry is the default, so a live session cannot honour the
        // alias. It is still a valid request: the next session can start from
        // the agent's own default, so the change is deferred rather than
        // refused. Silently keeping the current model while the summary says
        // `default` would not be honest; detaching the session for the next
        // turn is.
        if self.policy.is_default_model(model) {
            return Err(HarnessError::Deferred {
                harness: self.policy.harness,
                feature: format!(
                    "the agent's default model (choose a model id to switch now: {})",
                    available_models(&self.info)
                ),
            });
        }
        self.fold_config(None);
        // Kiro reveals its catalogue by writing "auto", with no way to
        // restore an unknown default. Only do that when starting a session.
        // fx cannot switch providers while Stop may be restoring this turn.
        if (self.client.vendor() == AcpVendor::Kiro
            && self.info.models.is_empty()
            && super::kiro::is_v3(&self.client.capabilities().raw))
            || (self.client.vendor() == AcpVendor::Fx && self.prompt_running.load(Ordering::SeqCst))
        {
            return Err(HarnessError::Deferred {
                harness: self.policy.harness,
                feature: "selecting the model at the start of the next turn".into(),
            });
        }
        let result = select_model(
            &self.client,
            &mut self.info,
            &self.policy,
            model,
            Selection::Live,
        )
        .await;
        self.mode_guard.check();
        result
    }

    async fn set_reasoning_effort(&mut self, effort: Option<&str>) -> Result<(), HarnessError> {
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::Transport {
                harness: self.policy.harness,
                message: "session is shut down".into(),
            });
        }
        if self.client.vendor() == AcpVendor::Fx && self.prompt_running.load(Ordering::SeqCst) {
            return Err(HarnessError::Deferred {
                harness: self.policy.harness,
                feature: "selecting reasoning effort at the start of the next turn".into(),
            });
        }
        let Some(effort) = effort.map(str::trim).filter(|effort| !effort.is_empty()) else {
            return Err(HarnessError::Unsupported {
                harness: self.policy.harness,
                feature: "resetting reasoning effort on a live session; restart the session".into(),
            });
        };
        self.fold_config(None);
        let Some(config_id) = self.info.effort_config_id.clone() else {
            return Err(HarnessError::Unsupported {
                harness: self.policy.harness,
                feature: format!("reasoning effort `{effort}`; the agent exposes no effort option"),
            });
        };
        let Some((value, wire)) = self.info.resolve_effort(effort) else {
            return Err(HarnessError::Unsupported {
                harness: self.policy.harness,
                feature: format!(
                    "reasoning effort `{effort}`; the agent offers: {}",
                    self.info.efforts.join(", ")
                ),
            });
        };
        let config = self
            .client
            .set_config_option(&self.session_id, &config_id, &wire)
            .await
            .map_err(|error| map_acp_error(error, self.policy.harness))?;
        self.info.current_effort = Some(value);
        self.fold_config(config);
        self.mode_guard.check();
        Ok(())
    }

    async fn send(&mut self, input: UserInput) -> Result<(), HarnessError> {
        let harness = self.policy.harness;
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::NotSent {
                harness,
                message: "session is shut down".into(),
            });
        }
        // A Stop that arrived after the previous turn's prompt had already
        // completed must not colour this turn; the flag belongs to one prompt.
        // It is cleared only once this send owns the prompt slot, so a rejected
        // concurrent send cannot clear a running turn's stop flag.
        if self.prompt_running.swap(true, Ordering::SeqCst) {
            return Err(HarnessError::Transport {
                harness,
                message: "a turn is already running".into(),
            });
        }
        // Before the gate forgets the last Stop, so one the guard was about to
        // make for the previous turn cannot reach this prompt.
        self.mode_guard.prepare();
        self.stop_gate.prepare(&self.interrupt_requested);

        let mut attachments = input.attachments;
        if self.first_send {
            attachments.extend(self.first_attachments.iter().cloned());
        }
        let compact = self
            .client
            .vendor()
            .compacts_with_a_request(&self.capabilities, &input.text);
        let reply_expected = !input.text.trim_start().starts_with('/');
        let (text, capabilities) = (input.text, self.capabilities.clone());
        let content =
            match attachments::build_off_thread(harness, attachments, move |attachments| {
                build_prompt(&text, attachments, &capabilities, harness)
            })
            .await
            {
                Ok(content) => content,
                Err(error) => {
                    self.prompt_running.store(false, Ordering::SeqCst);
                    return Err(error);
                }
            };

        // The agent may have changed its level since the last prompt.
        self.fold_config(None);
        if let Err(message) = self.mode_guard.before_prompt(&mut self.info).await {
            self.prompt_running.store(false, Ordering::SeqCst);
            return Err(HarnessError::NotSent { harness, message });
        }

        // Where the agent's own log stands before this prompt, so the turn's
        // end can be checked against the steps this prompt adds (ADR-213). A
        // slow or unreadable log only skips the check.
        let outcome_log = match self.outcome_log.clone() {
            Some(log) => tokio::time::timeout(OUTCOME_MARK_TIMEOUT, log.mark())
                .await
                .ok()
                .flatten()
                .map(|mark| (log, mark)),
            None => None,
        };

        let client = self.client.clone();
        let session_id = self.session_id.clone();
        let shared = self.shared.clone();
        let prompt_running = self.prompt_running.clone();
        let interrupt_requested = self.interrupt_requested.clone();
        let started = Instant::now();
        let policy = self.policy.clone();

        // Wait until `session/prompt` is on the agent's stdin before returning:
        // an interrupt after this point can safely be sent as a cancel.
        //
        // Tell the bridge a turn is starting before the frame can be read: a
        // `session/update` that follows is this turn's, while one that follows
        // the settlement of the previous turn is not (and is dropped there).
        // The generation tags this turn so a settlement only closes its own
        // prompt's span.
        //
        // Everything above can take seconds (images are decoded one at a
        // time), and a Stop meanwhile has no prompt to cancel: it keeps this
        // one from being written at all.
        let first_send = &mut self.first_send;
        let written = self
            .stop_gate
            .write(&interrupt_requested, async {
                *first_send = false;
                {
                    let mut shared = lock(&shared);
                    shared.turn_text.clear();
                    shared.tool_labels.clear();
                    shared.reply_expected = reply_expected;
                    shared.log_answered = false;
                    shared.state = AgentState::Thinking;
                    shared.vendor.prompt_sent_at = Some(tokio::time::Instant::now());
                }
                let generation = client.begin_prompt();
                let _ = client.queue_behind_reader(AcpEvent::PromptStarted { generation });
                let started = if compact {
                    client.start_kiro_compaction(&session_id).await
                } else {
                    client.start_prompt(&session_id, &content).await
                };
                (generation, started)
            })
            .await;
        let Some((generation, started_prompt)) = written else {
            self.prompt_running.store(false, Ordering::SeqCst);
            return Err(HarnessError::NotSent {
                harness,
                message: self
                    .mode_guard
                    .take_stopped()
                    .unwrap_or_else(|| "stopped before sending the prompt".into()),
            });
        };
        let pending = match started_prompt {
            Ok(pending) => pending,
            Err(error) => {
                self.prompt_running.store(false, Ordering::SeqCst);
                // No turn is running after this failed write: close the span
                // the `PromptStarted` marker opened, so a late update from the
                // previous turn is dropped instead of reaching this one.
                let _ = client.queue_behind_reader(AcpEvent::Settled {
                    generation,
                    events: Vec::new(),
                });
                // A prompt that failed before its frame reached the agent is
                // the same death the prompt task would report: name the I/O
                // error, the agent's stderr and its exit, so the daemon's one
                // failure row keeps the agent's last words and any rate-limit
                // reset in them. A write timeout kills the agent just like a
                // close, so it must also read the stderr the agent printed
                // before it stopped reading: that is where a provider limit
                // names its reset, and the daemon arms the resume from it.
                let detail = if matches!(error, AcpError::Closed { .. } | AcpError::Timeout { .. })
                {
                    prompt_write_detail(&client, error.to_string(), &policy.label).await
                } else {
                    error.to_string()
                };
                let limit = policy.limit(&detail);
                {
                    let mut shared = lock(&self.shared);
                    shared.state = if limit.is_some() {
                        AgentState::RateLimited
                    } else {
                        AgentState::Error
                    };
                    shared.last_turn = Some(TurnReport {
                        num_turns: 0,
                        duration_ms: millis(started.elapsed()),
                        duration_api_ms: 0,
                        cost_micros: 0,
                        is_error: true,
                        stop_reason: None,
                        subtype: Some("error".into()),
                    });
                }
                // A closed writer before the prompt frame was accepted is a
                // definite pre-write failure: the agent never saw the text, so
                // the daemon can put it back instead of treating it as unclear.
                let unwritten = matches!(error, AcpError::Closed { .. });
                let mapped = map_acp_error(error, harness);
                // A parsed limit travels as its own typed error so the daemon
                // can arm the resume without parsing the text of a failure
                // that came from another adapter. Everything else keeps the
                // merged detail and the error variant the ACP layer chose.
                return Err(match limit {
                    Some(limit) => HarnessError::RateLimited {
                        harness,
                        message: detail,
                        limit,
                        unsent: unwritten,
                    },
                    None => match mapped {
                        HarnessError::Transport { harness, .. } if unwritten => {
                            HarnessError::NotSent {
                                harness,
                                message: detail,
                            }
                        }
                        HarnessError::Transport { harness, .. } => HarnessError::Transport {
                            harness,
                            message: detail,
                        },
                        other => other,
                    },
                });
            }
        };

        let task_policy = policy.clone();
        let following = self.following.clone();
        let mode_guard = self.mode_guard.clone();
        let reopen = self.reopen.clone().map(|reopen| {
            self.fold_config(None);
            (reopen, vendor_events::FxSelection::from(&self.info))
        });
        self.prompt_task = Some(tokio::spawn(async move {
            let policy = task_policy;
            let mut previous = Usage::default();
            // Events that go ahead of the turn's own last ones.
            let mut receipts = Vec::new();
            let mut result = pending.wait().await;
            let boundary = loop {
                let mut boundary = following.lock().await;
                let Some(next) = boundary.pop_front() else {
                    break boundary;
                };
                drop(boundary);
                let key = next.request_key().to_owned();
                let answer = next.wait().await;
                result = vendor_events::follow(
                    client.vendor(),
                    result,
                    answer,
                    &key,
                    &shared,
                    &mut previous,
                    &mut receipts,
                );
            };
            let duration_ms = millis(started.elapsed());
            // Read the stop flag before releasing the prompt slot: a new send
            // clears the flag for its own turn, so this turn must classify
            // first.
            let interrupted = interrupt_requested.swap(false, Ordering::SeqCst)
                || result.as_ref().is_ok_and(|prompt| prompt.cancelled());
            // Before the slot is free: the next prompt needs the session open.
            if interrupted && client.take_fx_subagents() {
                receipts.extend(
                    vendor_events::stop_fx_subagents(&client, &session_id, reopen, &policy).await,
                );
            }
            prompt_running.store(false, Ordering::SeqCst);
            drop(boundary);
            // A turn rein stopped for its permission level failed: nobody
            // pressed Stop.
            let level_failure = mode_guard.take_stopped();
            let interrupted = interrupted && level_failure.is_none();
            match result {
                Ok(prompt) => {
                    let mut usage = usage_from_acp(&prompt.usage, duration_ms);
                    usage.merge(&previous);
                    let turn_text = lock(&shared).turn_text.clone();
                    let mut limit = policy.limit(&turn_text);
                    // A `refusal` the adapter reads as a usage limit (ADR-213).
                    let refusal_limit = policy
                        .refusal_limit
                        .filter(|_| !interrupted && prompt.stop_reason == "refusal");
                    // A completed `end_turn` can hide a turn that died upstream,
                    // and a quota `refusal` carries no reset time; the agent's
                    // own log says (ADR-213).
                    let logged = match outcome_log {
                        Some((log, mark))
                            if !interrupted && (prompt.completed() || refusal_limit.is_some()) =>
                        {
                            tokio::time::timeout(OUTCOME_READ_TIMEOUT, log.outcome(mark))
                                .await
                                .unwrap_or(LoggedOutcome::Unknown)
                        }
                        _ => LoggedOutcome::Unknown,
                    };
                    let mut logged_failure = None;
                    match logged {
                        LoggedOutcome::Unknown => {}
                        LoggedOutcome::Answered if prompt.completed() => {
                            lock(&shared).log_answered = true;
                        }
                        LoggedOutcome::Answered => {}
                        LoggedOutcome::Limited { message, reset_at } => {
                            if limit.is_none() {
                                limit = Some(LimitSignal { reset_at, message });
                            }
                        }
                        LoggedOutcome::Failed {
                            message,
                            retryable,
                            history_rejected,
                        } => logged_failure = Some((message, retryable, history_rejected)),
                    }
                    if let Some(message) = level_failure {
                        // A guard stop must never schedule another turn.
                        limit = None;
                        logged_failure = Some((message, false, false));
                    }
                    // A bare quota `refusal` is the limit even when the log has
                    // nothing to add.
                    if let Some(message) = refusal_limit
                        && limit.is_none()
                        && logged_failure.is_none()
                    {
                        limit = Some(LimitSignal {
                            reset_at: None,
                            message: message.to_owned(),
                        });
                    }
                    let status = if interrupted {
                        TurnStatus::Interrupted
                    } else if logged_failure.is_some() {
                        TurnStatus::Failed
                    } else if prompt.completed() || (refusal_limit.is_some() && limit.is_some()) {
                        // A quota `refusal` settles like an `end_turn` that hit
                        // a limit: the limit, not a failure, explains it.
                        TurnStatus::Completed
                    } else if prompt.token_limited() {
                        TurnStatus::TokenLimit
                    } else if prompt.turn_limited() {
                        TurnStatus::TurnLimit
                    } else {
                        TurnStatus::Failed
                    };
                    {
                        let mut shared = lock(&shared);
                        shared.last_turn = Some(TurnReport {
                            num_turns: 1,
                            duration_ms,
                            duration_api_ms: 0,
                            cost_micros: 0,
                            is_error: status == TurnStatus::Failed,
                            stop_reason: (!prompt.stop_reason.is_empty())
                                .then(|| prompt.stop_reason.clone()),
                            subtype: None,
                        });
                        shared.state = turn_state(status, limit.is_some());
                    }
                    let mut settled = receipts;
                    if let Some(signal) = limit {
                        settled.push(HarnessEvent::LimitHit {
                            reset_at: signal.reset_at,
                            auto_resume: signal.reset_at.is_some(),
                        });
                    }
                    if !prompt.usage.is_empty() {
                        settled.push(HarnessEvent::Usage {
                            usage: usage.clone(),
                        });
                    }
                    if let Some((message, retryable, history_rejected)) = logged_failure {
                        if history_rejected {
                            settled.push(HarnessEvent::NativeHistoryRejected {
                                message: message.clone(),
                            });
                        }
                        settled.push(HarnessEvent::Error { message, retryable });
                    } else if status == TurnStatus::Failed {
                        let message = if prompt.stop_reason.trim().is_empty() {
                            "the agent ended the turn without a stop reason".to_owned()
                        } else {
                            policy.stop_message(&prompt.stop_reason)
                        };
                        settled.push(HarnessEvent::Error {
                            message,
                            retryable: true,
                        });
                    }
                    settled.push(HarnessEvent::TurnCompleted { status, usage });
                    // Queued behind the frames the reader has already read, so
                    // the turn's last update can never arrive after its
                    // completion (see `AcpEvent::Settled`).
                    let _ = client.queue_behind_reader(AcpEvent::Settled {
                        generation,
                        events: settled,
                    });
                }
                Err(error) => {
                    // A transport death reaches this task and the bridge
                    // separately: the stdout close fails the prompt here, while
                    // the supervisor reaps the process and builds its exit
                    // report (status plus the stderr the reader drained). The
                    // close can win that race, so wait briefly for the report:
                    // the one row this turn publishes should name the exit and
                    // the agent's last words - including any rate-limit reset -
                    // rather than settle for the bare close notice.
                    let exit = if client.is_supervised() && matches!(error, AcpError::Closed { .. })
                    {
                        client.wait_for_exit(DEATH_DETAIL_WAIT).await
                    } else {
                        None
                    };
                    let exit = exit
                        .as_ref()
                        .map(|report| exit_detail(&policy.label, &report.status, &report.stderr));
                    // A named agent writes its refusals for the person.
                    let refusal = client.vendor().prompt_failure(&error);
                    let mut detail = match &error {
                        AcpError::Rpc {
                            data: Some(data), ..
                        } if crate::is_context_overflow(&crate::context::provider_error(
                            data, "",
                        )) =>
                        {
                            "Context window exceeded".to_owned()
                        }
                        _ => match &refusal {
                            Some((message, _)) => message.clone(),
                            None => error.to_string(),
                        },
                    };
                    match &exit {
                        // The exit report is this death's specific account: it
                        // wins over the generic close notice even when its text
                        // is shorter, and it already appends the stderr it
                        // drained.
                        Some(report) => {
                            detail = merge_transport_detail(detail, true, report.clone(), false);
                        }
                        None if refusal.is_some() => {}
                        None => {
                            // No process to wait for (an in-process transport):
                            // the ring's tail is all the adapter knows.
                            let stderr = client.stderr_tail();
                            detail = merged_detail(detail, &stderr);
                        }
                    }
                    if let Some(message) = &level_failure {
                        detail = message.clone();
                    }
                    let quota = level_failure
                        .is_none()
                        .then(|| rpc_error::quota_limit(&error))
                        .flatten();
                    // Every later prompt to this process would fail the same
                    // way. It ends before the turn does, so the next message
                    // continues the conversation in a new one. This prompt is
                    // not sent again: it may have run tools already.
                    let lost_session = client.vendor().lost_session(&error);
                    if lost_session {
                        detail.push_str(
                            "\nThe next message continues the conversation in a new process.",
                        );
                        client.kill();
                    }
                    // The guard's message quotes the agent, but is no limit.
                    let limit = quota.clone().or_else(|| {
                        level_failure
                            .is_none()
                            .then(|| policy.limit(&detail))
                            .flatten()
                    });
                    let usage = Usage {
                        duration_ms,
                        ..Usage::default()
                    };
                    {
                        let mut shared = lock(&shared);
                        shared.state = if limit.is_some() {
                            AgentState::RateLimited
                        } else {
                            AgentState::Error
                        };
                        shared.last_turn = Some(TurnReport {
                            num_turns: 0,
                            duration_ms,
                            duration_api_ms: 0,
                            cost_micros: 0,
                            is_error: true,
                            stop_reason: None,
                            subtype: Some("error".into()),
                        });
                    }
                    let mut settled = receipts;
                    if let Some(signal) = limit {
                        // The code says that it is a limit; only the agent's
                        // words say which one.
                        if quota.is_some() {
                            settled.push(HarnessEvent::Notice {
                                message: detail.trim().to_string(),
                            });
                        }
                        settled.push(HarnessEvent::LimitHit {
                            reset_at: signal.reset_at,
                            auto_resume: signal.reset_at.is_some(),
                        });
                    } else {
                        // A prompt that failed because the transport is gone is
                        // the same death the bridge reports on its own stream:
                        // tag it so the two are one row. Any other failure here
                        // (a protocol or RPC error) stays an ordinary error and
                        // is never collapsed with a transport death. `wait()`
                        // takes no deadline, so `Closed` is the only transport
                        // error this task can see.
                        let message = detail.trim().to_string();
                        // A report that carries the exit status and the drained
                        // stderr is the non-retryable exit report, exactly as
                        // the bridge tags the same death; only the bare close
                        // notice is retryable.
                        let retryable = level_failure.is_none()
                            && refusal.as_ref().is_none_or(|(_, retryable)| *retryable)
                            && exit.is_none()
                            && !matches!(
                                error,
                                AcpError::Protocol { .. } | AcpError::OutsideWorkspace { .. }
                            );
                        let event = if let AcpError::Closed { kind, .. } = &error {
                            // The kind is the close the client observed: a
                            // closed stdout is an EOF, a failed writer a write
                            // failure, a reaped process the exit report. A
                            // reaped process outranks it, because its report is
                            // the specific account of the death.
                            HarnessEvent::TransportClosed {
                                message,
                                retryable,
                                kind: if exit.is_some() {
                                    TransportCloseKind::Exit
                                } else {
                                    *kind
                                },
                                // A death whose detail names a reset is in the
                                // limit branch above, so this report carries
                                // none.
                                reset_at: None,
                            }
                        } else {
                            HarnessEvent::Error { message, retryable }
                        };
                        settled.push(event);
                    }
                    settled.push(HarnessEvent::TurnCompleted {
                        status: TurnStatus::Failed,
                        usage,
                    });
                    // Queued behind the frames the reader has already read, so
                    // the failure row and completion land after every update
                    // this turn produced (see `AcpEvent::Settled`).
                    let _ = client.queue_behind_reader(AcpEvent::Settled {
                        generation,
                        events: settled,
                    });
                }
            }
        }));

        Ok(())
    }

    fn interrupt_handle(&self) -> Option<crate::InterruptHandle> {
        let harness = self.policy.harness;
        let stopper = self.mode_guard.stopper();
        Some(crate::InterruptHandle::new(move || {
            let stopper = stopper.clone();
            async move {
                stopper
                    .stop()
                    .await
                    .map_err(|error| map_acp_error(error, harness))
            }
        }))
    }

    async fn respond_approval(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
        option_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        let harness = self.policy.harness;
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::NotSent {
                harness,
                message: "session is shut down".into(),
            });
        }
        let pending = {
            let mut shared = lock(&self.shared);
            match shared.pending.remove(approval_id) {
                Some(pending) => pending,
                // A Stop or a shutdown already answered it `cancelled` and
                // withdrew the card: this answer came too late to count.
                None if shared.withdrawn.contains(approval_id) => {
                    return Err(HarnessError::Withdrawn {
                        harness,
                        message: format!(
                            "approval `{approval_id}` was cancelled when the turn stopped"
                        ),
                    });
                }
                None => {
                    return Err(HarnessError::Protocol {
                        harness,
                        message: format!("approval `{approval_id}` is not pending"),
                    });
                }
            }
        };
        let selected = select_permission_option(&pending.options, decision, option_id);
        if decision == ApprovalDecision::Approve && selected.is_none() {
            return Err(HarnessError::Protocol {
                harness,
                message: "the agent offered no allow option for this request".into(),
            });
        }
        // Before the answer: the agent switches as soon as it reads it. A
        // subagent's session switches its own mode, not this one's.
        let replaced = if decision == ApprovalDecision::Approve
            && pending.switches_mode
            && pending.session_id == self.session_id
            && let Some(option) = pending
                .options
                .iter()
                .find(|option| selected.as_deref() == Some(option.option_id.as_str()))
            && !is_reject_option(option)
            // Without a kind only an option that names a mode is clear.
            && (is_allow_option(option)
                || self
                    .policy
                    .permissions
                    .runtime_mode(&option.option_id)
                    .is_some())
        {
            self.mode_guard.approve_for_turn(
                pending.generation,
                &option.option_id,
                option_id == Some(option.option_id.as_str()),
            )
        } else {
            None
        };
        // The answer is only queued for the writer. A closed writer, or a
        // queue that stayed full until the transport was torn down, never
        // wrote it.
        if let Err(error) = self
            .client
            .respond_permission(&pending.request_id, selected.as_deref())
            .await
        {
            if let Some(previous) = replaced {
                self.mode_guard.undo_approval(previous);
            }
            return Err(HarnessError::NotSent {
                harness,
                message: error.to_string(),
            });
        }
        self.set_state(AgentState::Thinking);
        Ok(())
    }

    fn events(&mut self) -> BoxStream<'static, HarnessEvent> {
        match self.events_rx.take() {
            Some(receiver) => ReceiverStream::new(receiver).boxed(),
            None => futures::stream::empty().boxed(),
        }
    }

    fn session_id(&self) -> Option<String> {
        Some(self.session_id.clone())
    }

    fn is_closed(&self) -> bool {
        self.closed || self.client.is_closed()
    }

    fn transport_health(&self) -> Option<TransportHealth> {
        Some(self.client.transport_health())
    }

    fn agent_state(&self) -> AgentState {
        lock(&self.shared).state
    }

    fn last_turn(&self) -> Option<TurnReport> {
        lock(&self.shared).last_turn.clone()
    }

    fn touched_paths(&self) -> Vec<String> {
        lock(&self.shared).touched.clone()
    }

    fn stderr_tail(&self) -> String {
        self.client.stderr_tail()
    }

    async fn shutdown(&mut self) -> Result<(), HarnessError> {
        let harness = self.policy.harness;
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.shutting_down.store(true, Ordering::SeqCst);
        // No one answers these after the session closes: tell the agent now.
        // This also flushes what was queued before, such as the `cancelled`
        // answer the daemon sent for a turn that just settled, so closing
        // stdin cannot drop it.
        cancel_pending_permissions(&self.client, &self.shared, &self.events_tx, true).await;

        if self.close_session
            && let Err(error) = self.client.close_session(&self.session_id).await
        {
            tracing::debug!(
                target: "rein_harness::acp",
                %error,
                "session/close failed; shutdown continues"
            );
        }
        if let Some(task) = self.prompt_task.take() {
            task.abort();
        }
        let outcome = self
            .client
            .shutdown()
            .await
            .map_err(|error| map_acp_error(error, harness));
        self.bridge.abort();
        outcome
    }
}

impl Drop for AcpSession {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.shutting_down.store(true, Ordering::SeqCst);
        if let Some(task) = self.prompt_task.take() {
            task.abort();
        }
        self.bridge.abort();
        // Best effort: never leave an orphaned agent (ADR-021).
        self.client.kill();
    }
}

#[derive(Debug)]
struct PendingApproval {
    request_id: Value,
    options: Vec<AcpPermissionOption>,
    /// The session that asked. A subagent can have one of its own.
    session_id: String,
    /// The prompt it was asked in.
    generation: u64,
    /// Whether the agent asks to change its own mode (to leave plan mode, say).
    switches_mode: bool,
}

#[derive(Debug)]
struct AcpShared {
    state: AgentState,
    touched: Vec<String>,
    tool_started: HashMap<String, DateTime<Utc>>,
    tool_labels: HashMap<String, ToolLabel>,
    pending: HashMap<String, PendingApproval>,
    /// Approvals a Stop or a shutdown answered `cancelled` and withdrew: a
    /// late answer to one is [`HarnessError::Withdrawn`]. Bounded.
    withdrawn: HashSet<String>,
    /// The newest prompt generation whose permission requests a Stop
    /// cancelled. A request of that generation the bridge has not shown yet
    /// is answered `cancelled` instead of becoming a card.
    cancelled_through: u64,
    turn_text: String,
    /// Whether the running turn's prompt asks for a reply. A slash command
    /// can legitimately finish without one.
    reply_expected: bool,
    /// The agent's own log shows the model answered the running turn, so an
    /// empty stream is not a lost reply (ADR-213).
    log_answered: bool,
    last_turn: Option<TurnReport>,
    /// Paces the proof of life sent for thoughts, which rein does not show
    /// (ADR-201).
    progress: crate::progress::ProgressThrottle,
    /// What rein keeps for an agent it supports by name.
    vendor: vendor_events::VendorState,
}

/// The raw fields of a tool call, merged across its `tool_call` and
/// `tool_call_update` frames.
///
/// Updates often carry only a status or output. Caching the raw fields instead
/// of a derived name and summary lets a later title change reach the row while
/// a status-only update cannot rename a kind-only call to "other".
#[derive(Debug, Default)]
struct ToolLabel {
    /// Last non-empty `name` the agent sent.
    name: Option<String>,
    /// Last non-empty title.
    title: Option<String>,
    /// Last kind the agent sent.
    kind: Option<AcpToolKind>,
    /// Last raw input the agent sent.
    raw_input: Option<Value>,
    /// Last locations the agent sent.
    locations: Vec<AcpLocation>,
    /// Preview of the last `content` that showed something.
    content: Option<String>,
    /// Preview of the last raw output that showed something.
    raw_output: Option<String>,
    /// Diffstat of the last `content` that held a diff.
    diff: Option<rein_protocol::ToolStats>,
    /// Match count of the last output, read as a search's.
    matches: Option<rein_protocol::ToolStats>,
}

impl ToolLabel {
    /// Merges the fields this frame carries; absent fields keep their value.
    fn merge(&mut self, call: &AcpToolCall) {
        if let Some(name) = call
            .raw
            .get("name")
            .and_then(Value::as_str)
            .filter(|name| !name.is_empty())
        {
            self.name = Some(name.to_owned());
        }
        if let Some(title) = call.title.as_deref().filter(|title| !title.is_empty()) {
            self.title = Some(title.to_owned());
        }
        if call.raw.get("kind").is_some() {
            self.kind = Some(call.kind.clone());
        }
        if let Some(input) = call
            .raw
            .get("rawInput")
            .or_else(|| call.raw.get("raw_input"))
        {
            self.raw_input = Some(input.clone());
        }
        if call.raw.get("locations").is_some() {
            self.locations = call.locations.clone();
        }
        // Only the bounded previews are kept, never an update's whole output.
        // A `content` that shows nothing (an empty list on a status-only
        // completion) does not blank a row that already has output.
        let content = call.content_preview();
        let raw_output = call.raw_preview();
        if self.kind() == AcpToolKind::Search {
            self.matches = call.match_stats().or(self.matches);
        }
        self.diff = call.diff_stats().or(self.diff);
        if content.is_some() {
            self.content = content;
        }
        if raw_output.is_some() {
            self.raw_output = raw_output;
        }
    }

    /// What the row shows as output: the content, else the raw output.
    fn output(&self) -> Option<String> {
        self.content.clone().or_else(|| self.raw_output.clone())
    }

    /// The call's diffstat, or a finished search's match count.
    fn stats(&self, call: &AcpToolCall) -> Option<rein_protocol::ToolStats> {
        self.diff.or_else(|| {
            (self.kind() == AcpToolKind::Search && call.status == AcpToolStatus::Completed)
                .then(|| self.matches.unwrap_or(AcpToolCall::NO_MATCHES))
        })
    }

    fn kind(&self) -> AcpToolKind {
        self.kind
            .clone()
            .unwrap_or(AcpToolKind::Other("other".into()))
    }

    fn name(&self) -> String {
        self.name
            .clone()
            .or_else(|| self.title.clone())
            .unwrap_or_else(|| self.kind().label().to_owned())
    }

    fn summary(&self) -> String {
        AcpToolCall::summary_of(
            self.title.as_deref(),
            self.raw_input.as_ref(),
            &self.locations,
        )
    }
}

impl AcpShared {
    fn new() -> Self {
        Self {
            state: AgentState::Idle,
            touched: Vec::new(),
            tool_started: HashMap::new(),
            tool_labels: HashMap::new(),
            pending: HashMap::new(),
            withdrawn: HashSet::new(),
            cancelled_through: 0,
            turn_text: String::new(),
            reply_expected: true,
            log_answered: false,
            last_turn: None,
            progress: crate::progress::ProgressThrottle::default(),
            vendor: vendor_events::VendorState::new(),
        }
    }
}

fn spawn_event_bridge(
    client: AcpClient,
    mut events: mpsc::Receiver<AcpEvent>,
    events_tx: mpsc::Sender<HarnessEvent>,
    shared: Arc<Mutex<AcpShared>>,
    shutting_down: Arc<AtomicBool>,
    policy: AcpSessionPolicy,
    mode_guard: Option<Arc<ModeGuard>>,
) -> tokio::task::JoinHandle<()> {
    let own_session = mode_guard
        .as_ref()
        .map(|guard| guard.session_id().to_owned());
    let check_mode = move || {
        if let Some(guard) = &mode_guard {
            guard.check();
        }
    };
    tokio::spawn(async move {
        // The prompt the bridge is following, if any. Updates can only belong
        // to a turn between its `PromptStarted` and its settlement, and only
        // when their generation is that prompt's: an update outside that span
        // (or a finished turn's late one) has no turn to land on.
        let mut running: Option<u64> = Some(0);
        // Whether the running turn showed anything: reply text, a tool call, a
        // plan or a raised hand. Reset when a prompt starts.
        let mut replied = false;
        // Whether the running turn already reported a usage limit, which says
        // why it showed nothing.
        let mut limited = false;
        while let Some(event) = events.recv().await {
            let mapped: Vec<HarnessEvent> = match event {
                AcpEvent::PromptStarted { generation } => {
                    running = Some(generation);
                    replied = false;
                    limited = false;
                    Vec::new()
                }
                // What a subagent's session can do is not the thread's.
                AcpEvent::SessionUpdate {
                    update: AcpUpdate::AvailableCommands { .. } | AcpUpdate::ConfigOptions { .. },
                    session_id,
                    ..
                } if own_session.as_ref().is_some_and(|own| *own != session_id) => Vec::new(),
                // An option change describes the session, not a turn. The
                // reader already recorded the list; tell the daemon to read
                // the controls again, whenever it arrives.
                AcpEvent::SessionUpdate {
                    update: AcpUpdate::ConfigOptions { config },
                    ..
                } if config.is_array() => {
                    check_mode();
                    vec![HarnessEvent::ControlsChanged]
                }
                // The mode and the slash commands are the session's as well.
                // The reader keeps the newest of each, so a queued one that is
                // already out of date changes nothing.
                AcpEvent::SessionUpdate {
                    update: AcpUpdate::CurrentMode { .. },
                    ..
                } => {
                    check_mode();
                    Vec::new()
                }
                AcpEvent::SessionUpdate {
                    update: AcpUpdate::AvailableCommands { commands },
                    session_id,
                    meta,
                    generation,
                } => {
                    let commands = client.announced_commands(&session_id).unwrap_or(commands);
                    let update = AcpUpdate::AvailableCommands { commands };
                    vendor_events::map(&client, update, &meta, generation, &shared)
                }
                AcpEvent::SessionUpdate { generation, .. } if running != Some(generation) => {
                    tracing::debug!(
                        target: "rein_harness::acp",
                        generation,
                        running = ?running,
                        "dropped a session update that belongs to no running turn"
                    );
                    Vec::new()
                }
                AcpEvent::SessionUpdate {
                    update,
                    meta,
                    generation,
                    ..
                } => {
                    let mapped = vendor_events::map(&client, update, &meta, generation, &shared);
                    replied |= mapped.iter().any(is_reply);
                    mapped
                }
                AcpEvent::PermissionRequest {
                    request_id,
                    request,
                    generation,
                } => {
                    replied = true;
                    let request = vendor_events::narrow(&client, request);
                    if let Some(option) =
                        vendor_events::answer(&client, &request, generation, &shared)
                    {
                        if let Err(error) =
                            client.respond_permission(&request_id, Some(option)).await
                        {
                            tracing::debug!(
                                target: "rein_harness::acp",
                                %error,
                                "could not answer a full access permission request"
                            );
                        }
                        continue;
                    }
                    match register_approval(
                        &request_id,
                        &request,
                        generation,
                        &shared,
                        &policy,
                        &shutting_down,
                    ) {
                        Some(asked) => {
                            vec![vendor_events::describe_approval(
                                &client, &request, &shared, asked,
                            )]
                        }
                        None => {
                            // A Stop or a shutdown already cancelled this
                            // prompt's requests: this one was still queued, or
                            // the agent asked while it stopped. It gets the
                            // same answer and is never shown.
                            if let Err(error) = client.respond_permission(&request_id, None).await {
                                tracing::debug!(
                                    target: "rein_harness::acp",
                                    %error,
                                    "could not answer a cancelled turn's permission request"
                                );
                            }
                            Vec::new()
                        }
                    }
                }
                AcpEvent::Notification { params, .. } => policy
                    .limit(&params.to_string())
                    .map(|signal| {
                        limited |= running.is_some();
                        vec![HarnessEvent::LimitHit {
                            reset_at: signal.reset_at,
                            auto_resume: signal.reset_at.is_some(),
                        }]
                    })
                    .unwrap_or_default(),
                AcpEvent::Closed { message, kind } => {
                    if shutting_down.load(Ordering::SeqCst) {
                        Vec::new()
                    } else {
                        vec![HarnessEvent::TransportClosed {
                            message,
                            retryable: true,
                            // The reader observed whether the stdout ended or a
                            // read failed; carry that instead of calling every
                            // close an EOF.
                            kind,
                            reset_at: None,
                        }]
                    }
                }
                AcpEvent::Exited {
                    status,
                    stderr,
                    deliberate,
                } => {
                    if deliberate || shutting_down.load(Ordering::SeqCst) {
                        // The client ended the process on purpose (a write
                        // deadline, a shutdown). The failure that caused it is
                        // already on the stream; a second exit row would
                        // duplicate it.
                        Vec::new()
                    } else {
                        // The exit report is always the specific account of the
                        // death, even when its stderr carries a typed limit: the
                        // limit is applied first, and the report itself still
                        // tells the pump that the session is dead so it detaches
                        // it instead of waiting for a stream end the held
                        // session keeps from happening.
                        let limit = policy.limit(&stderr);
                        let reset_at = limit.as_ref().and_then(|signal| signal.reset_at);
                        let mut events = Vec::new();
                        if let Some(signal) = limit {
                            events.push(HarnessEvent::LimitHit {
                                reset_at: signal.reset_at,
                                auto_resume: signal.reset_at.is_some(),
                            });
                        }
                        events.push(HarnessEvent::TransportClosed {
                            message: exit_detail(&policy.label, &status, &stderr),
                            retryable: false,
                            kind: TransportCloseKind::Exit,
                            // The report carries the reset too, so a consumer
                            // that only kept the exit report (the daemon's
                            // closed-completion wait, which may have already
                            // applied the typed limit ahead of it) still has
                            // it.
                            reset_at,
                        });
                        events
                    }
                }
                AcpEvent::Error { message, retryable } => {
                    vec![HarnessEvent::Error { message, retryable }]
                }
                AcpEvent::TransportClosed {
                    message,
                    retryable,
                    kind,
                } => {
                    vec![HarnessEvent::TransportClosed {
                        message,
                        retryable,
                        kind,
                        reset_at: None,
                    }]
                }
                // The prompt task queued these behind the frames it had
                // already seen, so they arrive after the turn's own updates
                // and before anything the reader reads next. Only the prompt
                // they name may close the running span: a settlement that
                // arrives after a newer prompt started belongs to the turn
                // before it and leaves that turn alone.
                AcpEvent::Settled {
                    generation,
                    mut events,
                } => {
                    if running == Some(generation) {
                        running = None;
                        // Every update the turn wrote is behind us, so an empty
                        // turn is known to be empty here and not in the prompt
                        // task, which can run ahead of this bridge.
                        if !replied
                            && !limited
                            && let Some(message) = policy.empty_reply_failure
                        {
                            fail_empty_reply(&mut events, message, &shared);
                        }
                        vendor_events::settle(&client, generation, &shared, &mut events);
                        // A change approved for this turn ends with it.
                        check_mode();
                    }
                    events
                }
            };
            for event in mapped {
                if events_tx.send(event).await.is_err() {
                    return;
                }
            }
        }
    })
}

/// Whether a mapped update is something the person sees as the agent's reply.
fn is_reply(event: &HarnessEvent) -> bool {
    match event {
        HarnessEvent::TextDelta { text } => !text.trim().is_empty(),
        HarnessEvent::ToolCall { .. } | HarnessEvent::Plan { .. } => true,
        _ => false,
    }
}

/// Turns a "completed" settlement of a turn that showed nothing into a
/// retryable failure (see [`AcpSessionPolicy::empty_reply_failure`]).
///
/// Only a completed turn is changed: a Stop, a limit or an agent-reported
/// failure already says what happened. A slash command may finish silently.
/// A limit read from the turn's own text (a thought, say) settles as
/// "completed" with a `LimitHit` beside it; that turn keeps its limit row and
/// its auto-resume, and is not called empty.
fn fail_empty_reply(events: &mut Vec<HarnessEvent>, message: &str, shared: &Arc<Mutex<AcpShared>>) {
    if events
        .iter()
        .any(|event| matches!(event, HarnessEvent::LimitHit { .. }))
    {
        return;
    }
    let Some(index) = events.iter().position(|event| {
        matches!(
            event,
            HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                ..
            }
        )
    }) else {
        return;
    };
    {
        let mut shared = lock(shared);
        // The agent's own log shows the model answered: the reply was real,
        // only nothing of it was streamed (ADR-213).
        if !shared.reply_expected || shared.state == AgentState::RateLimited || shared.log_answered
        {
            return;
        }
        shared.state = AgentState::Error;
        if let Some(report) = shared.last_turn.as_mut() {
            report.is_error = true;
        }
    }
    if let HarnessEvent::TurnCompleted { status, .. } = &mut events[index] {
        *status = TurnStatus::Failed;
    }
    events.insert(
        index,
        HarnessEvent::Error {
            message: message.to_owned(),
            retryable: true,
        },
    );
}

/// How an adapter-run ACP handshake failed.
#[derive(Debug)]
pub(crate) enum HandshakeError {
    /// The agent does not speak ACP as it was launched: it rejected the `acp`
    /// subcommand or one of its flags with a usage error, or answered
    /// `initialize` with "method not found". Only this may justify another
    /// transport. The second field is the agent's own usage-error line, cut
    /// short and redacted, when it printed one.
    Unavailable(HarnessError, Option<String>),
    /// ACP is there and failed for a real reason (sign-in, quota, a timeout, a
    /// crash). The error carries the agent's own words.
    Failed(HarnessError),
}

/// JSON-RPC's "method not found".
const METHOD_NOT_FOUND: i64 = -32_601;

/// How long a handshake that lost its transport waits for the exit report.
///
/// Longer than a turn's [`DEATH_DETAIL_WAIT`]: nothing is running yet, and
/// the stderr decides whether another transport is tried at all.
const HANDSHAKE_DETAIL_WAIT: Duration = Duration::from_secs(2);

/// Runs `initialize` and says whether a failure means ACP is unavailable.
///
/// [`AcpSession::start`] reuses the reply, so an adapter calls this first and
/// then starts the session as usual.
pub(crate) async fn handshake(
    client: &AcpClient,
    policy: &AcpSessionPolicy,
) -> Result<(), HandshakeError> {
    let error = match client.initialize().await {
        Ok(_) => return Ok(()),
        Err(error) => error,
    };
    // An agent that exits before it answers says why on stderr, and the
    // supervisor's exit report holds it once the pipe drained.
    let exit = if client.is_supervised() && matches!(error, AcpError::Closed { .. }) {
        client.wait_for_exit(HANDSHAKE_DETAIL_WAIT).await
    } else {
        None
    };
    let stderr = exit
        .as_ref()
        .map_or_else(|| client.stderr_tail(), |report| report.stderr.clone());
    let (unavailable, said) = match &error {
        AcpError::Rpc { code, .. } => (*code == METHOD_NOT_FOUND, None),
        AcpError::Closed { .. } => match usage_error_line(&stderr, &policy.label) {
            Some(line) => (true, crate::models::stderr_summary(line)),
            None => (false, None),
        },
        _ => (false, None),
    };
    let detail = match &exit {
        Some(report) => merged_detail(
            error.to_string(),
            &exit_detail(&policy.label, &report.status, &report.stderr),
        ),
        None => merged_detail(error.to_string(), &stderr),
    };
    let mapped = match map_acp_error(error, policy.harness) {
        HarnessError::Transport { harness, .. } => HarnessError::Transport {
            harness,
            message: detail,
        },
        HarnessError::Protocol { harness, .. } => HarnessError::Protocol {
            harness,
            message: detail,
        },
        // How to sign in is often only on stderr.
        HarnessError::AuthenticationRequired { harness, .. } => {
            HarnessError::AuthenticationRequired {
                harness,
                message: detail,
            }
        }
        other => other,
    };
    Err(if unavailable {
        HandshakeError::Unavailable(mapped, said)
    } else {
        HandshakeError::Failed(mapped)
    })
}

/// The words the common argument parsers print for an unknown subcommand or
/// flag.
const USAGE_MARKERS: &[&str] = &[
    "unrecognized subcommand",
    "unrecognized command",
    "unknown subcommand",
    "unknown command",
    "no such command",
    "no such subcommand",
    "invalid choice",
    "unexpected argument",
    "unrecognized arguments",
    "unrecognized argument",
    "unrecognized option",
    "unknown argument",
    "unknown option",
    "unknown flag",
    "flag provided but not defined",
];

/// The line that makes an agent's stderr a command-line usage error, if any:
/// the first line with a parser's unknown-subcommand or unknown-flag wording,
/// or else the first usage synopsis.
///
/// A synopsis must have a parser's shape, `usage: <program> …` (the agent's
/// own name, `program`) or `usage: <word> [`/`<`/`{`/`-…`, so account-usage
/// wording such as "Usage: 100% of your daily quota used" is not one. Cobra
/// puts the synopsis on the line after a bare `Usage:`, and that is read the
/// same way. A lone `error:` line is not enough to accept a looser synopsis:
/// quota and sign-in failures print one too.
///
/// Only stderr is read. An agent that prints its usage text on stdout leaves
/// an empty stderr and is classified as a real failure: the transport closed
/// before `initialize`, with its exit status. The ACP reader skips stdout lines
/// that are not frames without keeping them, since they can hold anything, so
/// they cannot decide this; a failure is the safe side, as it never hides a
/// real error behind the stream-json fallback.
fn usage_error_line<'a>(stderr: &'a str, program: &str) -> Option<&'a str> {
    let lines: Vec<&str> = stderr
        .lines()
        .map(str::trim)
        .filter(|line| !line.is_empty())
        .collect();
    if let Some(line) = lines.iter().find(|line| {
        let lower = line.to_ascii_lowercase();
        USAGE_MARKERS.iter().any(|marker| lower.contains(marker))
    }) {
        return Some(line);
    }
    lines.iter().enumerate().find_map(|(index, line)| {
        let lower = line.to_ascii_lowercase();
        let rest = lower.strip_prefix("usage:")?.trim();
        let synopsis = if rest.is_empty() {
            lines.get(index + 1)?.to_ascii_lowercase()
        } else {
            rest.to_owned()
        };
        is_synopsis(&synopsis, program).then_some(*line)
    })
}

/// Whether the text after `usage:` reads as a parser's synopsis.
fn is_synopsis(synopsis: &str, program: &str) -> bool {
    let mut words = synopsis.split_whitespace();
    let Some(first) = words.next() else {
        return false;
    };
    let name = first.rsplit(['/', '\\']).next().unwrap_or(first);
    let name = name.strip_suffix(".exe").unwrap_or(name);
    let program = program.trim().to_ascii_lowercase();
    if !program.is_empty() && name == program {
        return true;
    }
    let program_like = name.chars().any(|c| c.is_ascii_alphabetic())
        && name
            .chars()
            .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.'));
    program_like
        && words
            .next()
            .is_some_and(|next| next.starts_with(['[', '<', '{', '-']))
}

#[cfg(test)]
fn is_usage_error(stderr: &str) -> bool {
    usage_error_line(stderr, "agy").is_some()
}

/// Names what a prompt that never reached the agent's stdin left behind.
async fn prompt_write_detail(client: &AcpClient, detail: String, label: &str) -> String {
    let mut detail = detail;
    if client.is_supervised()
        && let Some(report) = client.wait_for_exit(DEATH_DETAIL_WAIT).await
    {
        detail = merged_detail(detail, &report.stderr);
        return merged_detail(detail, &exit_detail(label, &report.status, &report.stderr));
    }
    merged_detail(detail, &client.stderr_tail())
}

/// The non-retryable exit/status report's text.
///
/// The exit status is the specific account of the death, so it leads, and the
/// stderr the reader drained is appended when it has any. Both the bridge and
/// the failed-prompt path name a death this way, so the daemon merges the two
/// reports into the same row.
fn exit_detail(label: &str, status: &str, stderr: &str) -> String {
    let stderr = stderr.trim();
    if stderr.is_empty() {
        format!("{label} exited ({status})")
    } else {
        format!("{label} exited ({status}): {stderr}")
    }
}

/// Adds `extra` to a failure's detail when it says something new.
///
/// The agent's stderr and the exit status describe the same death as the
/// transport error, so they are merged instead of published as extra rows.
fn merged_detail(detail: String, extra: &str) -> String {
    let extra = extra.trim();
    if extra.is_empty() || detail.contains(extra) {
        return detail;
    }
    most_specific_detail(detail.clone(), format!("{detail}\n{extra}"))
}

/// Registers a permission request as an answerable card, or returns `None`
/// when a Stop already cancelled its prompt generation (or the session is
/// closing): the caller then answers it `cancelled`. Checked under the same
/// lock the Stop drains the pending map under, so every request is either
/// drained by the Stop or refused here, exactly once.
fn register_approval(
    request_id: &Value,
    request: &AcpPermissionRequest,
    generation: u64,
    shared: &Arc<Mutex<AcpShared>>,
    policy: &AcpSessionPolicy,
    shutting_down: &AtomicBool,
) -> Option<HarnessEvent> {
    let approval_id = approval_id(request_id);
    let kind = approval_kind(request);
    let prompt = approval_prompt(request, policy);
    let options = request
        .options
        .iter()
        .map(|option| ApprovalOption {
            id: option.option_id.clone(),
            label: option.name.clone(),
            decision: Some(if option.kind.starts_with("reject") {
                ApprovalDecision::Deny
            } else {
                ApprovalDecision::Approve
            }),
        })
        .collect();
    {
        let mut shared = lock(shared);
        let cancelled = generation != 0 && generation <= shared.cancelled_through;
        if cancelled || shutting_down.load(Ordering::SeqCst) {
            return None;
        }
        // A request may leave out what the call's own frame already said.
        let switches_mode = request.tool_call.as_ref().is_some_and(|call| {
            let known = shared
                .tool_labels
                .get(&call.tool_call_id)
                .and_then(|label| label.kind.as_ref())
                .filter(|_| call.raw.get("kind").is_none());
            matches!(known.unwrap_or(&call.kind),
                AcpToolKind::Other(kind) if kind == "switch_mode")
        });
        shared.pending.insert(
            approval_id.clone(),
            PendingApproval {
                request_id: request_id.clone(),
                options: request.options.clone(),
                session_id: request.session_id.clone(),
                generation,
                switches_mode,
            },
        );
        shared.state = AgentState::AwaitingApproval;
    }
    Some(HarnessEvent::ApprovalRequested {
        approval_id,
        kind,
        prompt,
        options,
        native_subagent: None,
        questions: Vec::new(),
    })
}

/// Withdraws every permission request the agent still waits on, for a Stop
/// or a shutdown, and answers each with ACP's `cancelled` outcome before the
/// `session/cancel` or the close that follows.
///
/// The requests leave the pending map, and their prompt generation is marked
/// cancelled, under one lock: a request still queued for the bridge, or one
/// the agent sends while it stops, is answered `cancelled` there and never
/// shown (see [`register_approval`]). Each card is withdrawn
/// ([`HarnessEvent::ApprovalWithdrawn`]) before the answers are queued, so it
/// reaches the daemon ahead of the turn's settlement, which can only follow
/// the cancel; a late answer from the person gets [`HarnessError::Withdrawn`].
/// With `flush` (a shutdown) the answers, and every frame queued before them,
/// are written before this returns, within one short deadline. A failed write
/// is only logged: the transport is going away, and the cancel or shutdown
/// that follows reports that.
async fn cancel_pending_permissions(
    client: &AcpClient,
    shared: &Mutex<AcpShared>,
    events: &mpsc::WeakSender<HarnessEvent>,
    flush: bool,
) {
    let generation = client.prompt_generation();
    let mut drained: Vec<(String, Value)> = {
        let mut shared = lock(shared);
        shared.cancelled_through = shared.cancelled_through.max(generation);
        if !shared.pending.is_empty() && shared.state == AgentState::AwaitingApproval {
            shared.state = AgentState::Thinking;
        }
        let drained: Vec<(String, Value)> = shared
            .pending
            .drain()
            .map(|(approval_id, pending)| (approval_id, pending.request_id))
            .collect();
        if shared.withdrawn.len() + drained.len() > WITHDRAWN_LIMIT {
            shared.withdrawn.clear();
        }
        shared
            .withdrawn
            .extend(drained.iter().map(|(approval_id, _)| approval_id.clone()));
        drained
    };
    if drained.is_empty() && !flush {
        return;
    }
    // The order the agent asked in, as far as its ids tell.
    drained.sort_by(|left, right| left.0.cmp(&right.0));
    if !drained.is_empty()
        && let Some(events) = events.upgrade()
    {
        let deadline = tokio::time::Instant::now() + WITHDRAW_SEND_TIMEOUT;
        for (approval_id, _) in &drained {
            let withdrawn = HarnessEvent::ApprovalWithdrawn {
                approval_id: approval_id.clone(),
            };
            if !matches!(
                tokio::time::timeout_at(deadline, events.send(withdrawn)).await,
                Ok(Ok(()))
            ) {
                tracing::debug!(
                    target: "rein_harness::acp",
                    "could not withdraw a cancelled permission card; the turn's end takes it down"
                );
                break;
            }
        }
    }
    let request_ids: Vec<Value> = drained
        .into_iter()
        .map(|(_, request_id)| request_id)
        .collect();
    if let Err(error) = client.cancel_permissions(&request_ids, flush).await {
        tracing::debug!(
            target: "rein_harness::acp",
            %error,
            "could not answer an open permission request `cancelled`"
        );
    }
}

fn approval_id(request_id: &Value) -> String {
    match request_id {
        Value::String(id) => id.clone(),
        other => other.to_string(),
    }
}

fn approval_kind(request: &AcpPermissionRequest) -> ApprovalKind {
    let Some(call) = &request.tool_call else {
        return ApprovalKind::Permission;
    };
    let name = tool_name(call)
        .unwrap_or_else(|| call.kind.label().to_string())
        .to_ascii_lowercase();
    if name.contains("ask_question") {
        return ApprovalKind::Question;
    }
    match call.kind {
        AcpToolKind::Execute => ApprovalKind::Command,
        AcpToolKind::Edit => ApprovalKind::FileChange,
        _ => ApprovalKind::Permission,
    }
}

fn approval_prompt(request: &AcpPermissionRequest, policy: &AcpSessionPolicy) -> String {
    let Some(call) = &request.tool_call else {
        return policy.permission_prompt.into();
    };
    if call
        .raw
        .pointer("/_meta/reinSdkApproval")
        .and_then(Value::as_bool)
        == Some(true)
    {
        let title = call.title.as_deref().unwrap_or_else(|| call.kind.label());
        let mut prompt = format!("Allow {title}?");
        for item in &call.content {
            if let super::ToolCallContent::Text(note) = item
                && !note.trim().is_empty()
            {
                prompt.push('\n');
                prompt.push_str(note);
            }
        }
        return prompt;
    }
    let name = tool_name(call).unwrap_or_else(|| call.kind.label().to_string());
    let summary = call.summary();
    if summary.is_empty() {
        format!("Allow `{name}`?")
    } else {
        format!("Allow `{name}` to {summary}?")
    }
}

fn select_permission_option(
    options: &[AcpPermissionOption],
    decision: ApprovalDecision,
    requested: Option<&str>,
) -> Option<String> {
    // A denial that names an option which allows is still a denial, and a
    // cancel chooses nothing.
    if let Some(requested) = requested
        && let Some(option) = options.iter().find(|option| option.option_id == requested)
        && match decision {
            ApprovalDecision::Approve => true,
            ApprovalDecision::Deny => is_reject_option(option) || !is_allow_option(option),
            ApprovalDecision::Cancel => false,
        }
    {
        return Some(requested.to_string());
    }
    match decision {
        ApprovalDecision::Approve => {
            once_first(options, "allow_once", "allow_always", is_allow_option)
        }
        ApprovalDecision::Deny => {
            once_first(options, "reject_once", "reject_always", is_reject_option)
        }
        ApprovalDecision::Cancel => None,
    }
}

/// The option a plain Approve or Deny picks when the person named none.
///
/// ACP does not order options, so the kind decides: the one-time option,
/// then any other that fits, and the lasting one only when nothing else
/// does. A plain Approve must not grant "always" because the agent listed
/// that first.
fn once_first(
    options: &[AcpPermissionOption],
    once: &str,
    always: &str,
    fits: fn(&AcpPermissionOption) -> bool,
) -> Option<String> {
    options
        .iter()
        .filter(|option| fits(option))
        .min_by_key(|option| match option.kind.as_str() {
            kind if kind == once => 0,
            kind if kind == always => 2,
            _ => 1,
        })
        .map(|option| option.option_id.clone())
}

fn is_allow_option(option: &AcpPermissionOption) -> bool {
    option.kind.starts_with("allow")
        || option.option_id.eq_ignore_ascii_case("allow")
        || option.option_id.to_ascii_lowercase().contains("approve")
}

fn is_reject_option(option: &AcpPermissionOption) -> bool {
    option.kind.starts_with("reject")
        || option.kind.starts_with("deny")
        || option.option_id.eq_ignore_ascii_case("deny")
        || option.option_id.to_ascii_lowercase().contains("reject")
}

fn map_update(update: &AcpUpdate, shared: &Arc<Mutex<AcpShared>>) -> Vec<HarnessEvent> {
    match update {
        AcpUpdate::AgentMessageChunk { .. } => match update.text() {
            Some(text) => {
                remember_turn_text(shared, &text);
                lock(shared).state = AgentState::Thinking;
                vec![HarnessEvent::TextDelta { text }]
            }
            None => Vec::new(),
        },
        AcpUpdate::AgentThoughtChunk { .. } => {
            if let Some(text) = update.text() {
                remember_turn_text(shared, &text);
            }
            let mut shared = lock(shared);
            shared.state = AgentState::Thinking;
            shared.progress.tick().into_iter().collect()
        }
        AcpUpdate::ToolCall { tool_call } | AcpUpdate::ToolCallUpdate { tool_call } => {
            vec![tool_event(tool_call, shared)]
        }
        AcpUpdate::Plan { entries } => {
            lock(shared).state = AgentState::Thinking;
            let entries = entries
                .iter()
                .map(|entry| PlanStep {
                    content: entry.content.clone(),
                    status: entry.status.clone(),
                    priority: entry.priority.clone(),
                })
                .collect();
            vec![HarnessEvent::Plan { entries }]
        }
        AcpUpdate::Usage { usage, context } => {
            let mut events = Vec::new();
            if !usage.is_empty() {
                events.push(HarnessEvent::Usage {
                    usage: usage_from_acp(usage, 0),
                });
            }
            if let Some(context) = context {
                events.push(HarnessEvent::ContextUsage {
                    used_tokens: context.used,
                    window: context.size,
                    source: crate::ContextSource::Request,
                });
            }
            events
        }
        AcpUpdate::AvailableCommands { commands } => {
            let advertised: Vec<_> = commands
                .iter()
                .map(|command| {
                    (
                        command.name.clone(),
                        command.description.clone(),
                        command.hint.clone(),
                    )
                })
                .collect();
            vec![HarnessEvent::CommandsAdvertised {
                commands: crate::commands::acp_commands(&advertised),
            }]
        }
        _ => Vec::new(),
    }
}

fn remember_turn_text(shared: &Arc<Mutex<AcpShared>>, text: &str) {
    let mut shared = lock(shared);
    if shared.turn_text.len().saturating_add(text.len()) > TURN_TEXT_LIMIT {
        let keep = TURN_TEXT_LIMIT.saturating_sub(text.len());
        let mut split = shared.turn_text.len().saturating_sub(keep);
        while split < shared.turn_text.len() && !shared.turn_text.is_char_boundary(split) {
            split += 1;
        }
        shared.turn_text = shared.turn_text[split..].to_string();
    }
    shared.turn_text.push_str(text);
}

fn tool_event(call: &AcpToolCall, shared: &Arc<Mutex<AcpShared>>) -> HarnessEvent {
    let tool_call_id = call.tool_call_id.clone();
    let status = tool_status(&call.status);
    let finished = matches!(
        call.status,
        AcpToolStatus::Completed | AcpToolStatus::Failed | AcpToolStatus::Cancelled
    );
    let mut shared = lock(shared);
    // `tool_call_update` often carries only a status or output; merge it into
    // the fields the agent already sent so the name, summary, output and
    // stats stay stable.
    let (name, summary, kind, locations, input, output, stats) = {
        let label = shared.tool_labels.entry(tool_call_id.clone()).or_default();
        label.merge(call);
        (
            label.name(),
            label.summary(),
            label.kind(),
            label.locations.clone(),
            label.raw_input.clone(),
            label.output(),
            label.stats(call),
        )
    };
    let started_at = shared
        .tool_started
        .entry(tool_call_id.clone())
        .or_insert_with(Utc::now)
        .to_owned();
    let completed_at = finished.then(Utc::now);
    if is_mutating(&kind, &name) {
        let mut paths: Vec<String> = locations
            .iter()
            .map(|location| location.path.clone())
            .collect();
        for path in call.paths() {
            if !paths.contains(&path) {
                paths.push(path);
            }
        }
        for path in paths {
            if shared.touched.len() < TOUCHED_PATH_LIMIT && !shared.touched.contains(&path) {
                shared.touched.push(path);
            }
        }
    }
    if finished {
        shared.tool_labels.remove(&tool_call_id);
    }
    shared.state = tool_state(&kind, &status);
    HarnessEvent::ToolCall {
        tool_call: ToolCall {
            tool_call_id,
            name,
            status,
            summary,
            input,
            output,
            started_at,
            completed_at,
            stats,
            is_command: match kind {
                AcpToolKind::Execute => Some(true),
                AcpToolKind::Other(_) => None,
                _ => Some(false),
            },
            mcp_app: None,
        },
    }
}

fn is_mutating(kind: &AcpToolKind, name: &str) -> bool {
    if matches!(kind, AcpToolKind::Edit) {
        return true;
    }
    let name = name.to_ascii_lowercase();
    matches!(
        name.as_str(),
        "write_to_file"
            | "replace_file_content"
            | "multi_replace_file_content"
            | "notebook_edit"
            | "sed_file"
            | "apply_patch"
            | "edit"
            | "write"
    )
}

fn tool_name(call: &AcpToolCall) -> Option<String> {
    call.raw
        .get("name")
        .and_then(Value::as_str)
        .filter(|name| !name.is_empty())
        .map(str::to_string)
        .or_else(|| call.title.clone().filter(|title| !title.is_empty()))
}

fn tool_status(status: &AcpToolStatus) -> ToolCallStatus {
    match status {
        AcpToolStatus::Pending | AcpToolStatus::InProgress => ToolCallStatus::Running,
        AcpToolStatus::Completed => ToolCallStatus::Completed,
        AcpToolStatus::Failed => ToolCallStatus::Failed,
        AcpToolStatus::Cancelled => ToolCallStatus::Failed,
        AcpToolStatus::Other(_) => ToolCallStatus::Running,
    }
}

fn tool_state(kind: &AcpToolKind, status: &ToolCallStatus) -> AgentState {
    match status {
        ToolCallStatus::Running => match kind {
            AcpToolKind::Edit => AgentState::Editing,
            AcpToolKind::Read | AcpToolKind::Fetch => AgentState::Reading,
            AcpToolKind::Search => AgentState::Searching,
            AcpToolKind::Think => AgentState::Thinking,
            _ => AgentState::RunningTool,
        },
        // A failed or denied call is a result the agent reads, not a failed
        // turn.
        ToolCallStatus::Completed | ToolCallStatus::Failed | ToolCallStatus::Denied => {
            AgentState::Thinking
        }
    }
}

fn turn_state(status: TurnStatus, limited: bool) -> AgentState {
    if limited {
        return AgentState::RateLimited;
    }
    match status {
        TurnStatus::Completed => AgentState::Done,
        TurnStatus::Failed | TurnStatus::TokenLimit | TurnStatus::TurnLimit => AgentState::Error,
        TurnStatus::Interrupted => AgentState::Idle,
    }
}

fn usage_from_acp(usage: &AcpUsage, duration_ms: u64) -> Usage {
    Usage {
        // The rein counter includes cached input; ACP reports it separately.
        input_tokens: usage
            .input_tokens
            .saturating_add(usage.cached_read_tokens)
            .saturating_add(usage.cached_write_tokens),
        output_tokens: usage.output_tokens,
        cached_input_tokens: usage.cached_read_tokens,
        cache_write_tokens: usage.cached_write_tokens,
        cost_micros: 0,
        duration_ms,
        ..Usage::default()
    }
}

fn build_prompt(
    text: &str,
    attachments: &[AttachmentRef],
    capabilities: &AgentCapabilities,
    harness: HarnessKind,
) -> Result<Vec<PromptContent>, HarnessError> {
    let mut content = Vec::new();
    let mut notes = Vec::new();
    let mut images = ImageBudget::default();

    for attachment in attachments {
        let name = attachment
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| attachment.id.to_string());
        let media_type = attachments::media_type(attachment);
        let class = AttachmentClass::of(&media_type, &attachment.path);

        if attachments::strategy(harness, class) == AttachmentDelivery::AcpImageBlock {
            if capabilities.image
                && let Some(image) = images.take(attachment)
            {
                content.push(PromptContent::image(
                    base64::engine::general_purpose::STANDARD.encode(&image.bytes),
                    image.media_type,
                ));
                continue;
            }
            if capabilities.image {
                notes.push(format!(
                    "[Attached image \"{name}\" could not be inlined; it is saved at: {}]",
                    attachment.path.display()
                ));
            } else {
                notes.push(attachments::path_line(attachment));
            }
            continue;
        }

        if capabilities.embedded_context
            && is_text_media(&media_type)
            && std::fs::metadata(&attachment.path)
                .map(|metadata| metadata.len() <= MAX_TEXT_RESOURCE_BYTES)
                .unwrap_or(false)
            && let Some(body) = attachments::read_text(&attachment.path)
        {
            content.push(PromptContent::resource_text(
                file_uri(&attachment.path),
                media_type,
                body,
            ));
            continue;
        }

        if capabilities.embedded_context {
            let size = std::fs::metadata(&attachment.path)
                .ok()
                .map(|metadata| metadata.len());
            content.push(PromptContent::resource_link(
                file_uri(&attachment.path),
                name,
                (!media_type.is_empty()).then_some(media_type),
                size,
            ));
        } else {
            notes.push(attachments::path_line(attachment));
        }
    }

    let mut full_text = text.to_string();
    if !notes.is_empty() {
        if !full_text.is_empty() {
            full_text.push('\n');
        }
        full_text.push_str(&notes.join("\n"));
    }
    if !full_text.trim().is_empty() {
        content.insert(0, PromptContent::text(full_text));
    }
    if content.is_empty() {
        content.push(PromptContent::text(String::new()));
    }
    Ok(content)
}

/// The `file:` address of `path`, with what an address cannot hold escaped.
fn file_uri(path: &Path) -> String {
    match reqwest::Url::from_file_path(path) {
        Ok(url) => url.into(),
        // Not an absolute path, which no address can name.
        Err(()) => format!("file://{}", path.display()),
    }
}

fn is_text_media(media_type: &str) -> bool {
    media_type.starts_with("text/")
        || matches!(
            media_type,
            "application/json"
                | "application/xml"
                | "application/javascript"
                | "application/x-javascript"
                | "application/toml"
                | "application/yaml"
                | "application/x-yaml"
        )
}

fn millis(duration: Duration) -> u64 {
    duration.as_millis().min(u128::from(u64::MAX)) as u64
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

mod mode_guard;
mod vendor_events;

use mode_guard::{HeldMode, ModeGuard, TurnStopper};

#[cfg(test)]
mod guard_tests;
#[cfg(test)]
mod instructions_tests;
#[cfg(test)]
mod permission_tests;
#[cfg(test)]
mod vendor_tests;

#[cfg(test)]
mod tests {
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    use super::*;
    use crate::acp::AcpClientConfig;
    use crate::acp::parse_session_update;
    use serde_json::json;

    #[test]
    fn sdk_approval_preserves_warnings() {
        let request = AcpPermissionRequest::from_value(&json!({
            "toolCall": {
                "toolCallId": "write",
                "title": "Edit file",
                "_meta": {"reinSdkApproval": true},
                "content": [{"type": "content", "content": {
                    "type": "text", "text": "This writes to a protected location."
                }}]
            }
        }));
        assert_eq!(
            approval_prompt(&request, &policy()),
            "Allow Edit file?\nThis writes to a protected location."
        );
    }

    pub(crate) fn policy() -> AcpSessionPolicy {
        AcpSessionPolicy {
            harness: HarnessKind::Acp,
            label: "test-agent".into(),
            failure_label: "test-agent".into(),
            permission_prompt: "The agent is requesting permission",
            detect_limit: |_, _| None,
            mode_for: default_mode,
            missing_mode_is_error: |_| false,
            permissions: AcpPermissions::Advertised,
            default_models: &["default"],
            model_list_label: "the agent offers",
            case_sensitive_default_models: false,
            fresh_without_load: true,
            config_options_first: false,
            empty_reply_failure: None,
            refusal_limit: None,
        }
    }

    pub(crate) fn acp_pair(
        workspace: &Path,
    ) -> (
        AcpClient,
        BufReader<tokio::io::DuplexStream>,
        tokio::io::DuplexStream,
    ) {
        let (client_write, agent_read) = tokio::io::duplex(64 * 1024);
        let (agent_write, client_read) = tokio::io::duplex(64 * 1024);
        let client = AcpClient::start_for_test(
            AcpClientConfig::new("/usr/local/bin/fake-acp", workspace),
            client_read,
            client_write,
        );
        (client, BufReader::new(agent_read), agent_write)
    }

    /// A client nobody talks to, for bridge tests that never write.
    fn idle_client() -> AcpClient {
        acp_pair(&std::env::temp_dir()).0
    }

    pub(crate) fn acp_spec(workspace: &Path) -> SessionSpec {
        SessionSpec {
            foreign: false,
            session_instructions: None,
            stable_instructions: None,
            prompt_suggestions: None,
            effort_named: false,
            workspace: workspace.to_path_buf(),
            model: "default".into(),
            runtime_mode: RuntimeMode::ApprovalRequired,
            reasoning_effort: None,
            fast: false,
            resume_id: None,
            native_fork: false,
            native_fork_turn: None,
            mcp_endpoint: None,
            env_overrides: std::collections::BTreeMap::new(),
            attachments: Vec::new(),
            agent_id: Some("test".into()),
            rewind: None,
        }
    }

    pub(crate) async fn next_frame(reader: &mut BufReader<tokio::io::DuplexStream>) -> Value {
        let mut line = String::new();
        reader.read_line(&mut line).await.expect("read a frame");
        serde_json::from_str(line.trim()).expect("valid json")
    }

    pub(crate) async fn send_frame(writer: &mut tokio::io::DuplexStream, frame: Value) {
        let mut bytes = serde_json::to_vec(&frame).expect("encode");
        bytes.push(b'\n');
        writer.write_all(&bytes).await.expect("write");
        writer.flush().await.expect("flush");
    }

    pub(crate) async fn handshake(
        reader: &mut BufReader<tokio::io::DuplexStream>,
        writer: &mut tokio::io::DuplexStream,
    ) {
        let initialize = next_frame(reader).await;
        assert_eq!(initialize["method"], "initialize");
        send_frame(
            writer,
            json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
        )
        .await;

        let new_session = next_frame(reader).await;
        assert_eq!(new_session["method"], "session/new");
        send_frame(
            writer,
            json!({"jsonrpc": "2.0", "id": new_session["id"], "result": {"sessionId": "s-1"}}),
        )
        .await;
    }

    async fn next_turn_status(events: &mut BoxStream<'static, HarnessEvent>) -> TurnStatus {
        while let Some(event) = events.next().await {
            if let HarnessEvent::TurnCompleted { status, .. } = event {
                return status;
            }
        }
        panic!("the event stream ended before the turn completed");
    }

    #[test]
    fn usage_errors_are_told_from_other_stderr() {
        for usage in [
            "error: unrecognized subcommand 'acp'",
            "Error: unknown command \"acp\" for \"agy\"",
            "agy: error: argument command: invalid choice: 'acp'",
            "Error: No such command 'acp'.",
            "error: unexpected argument '--process-per-session' found",
            "flag provided but not defined: -sandbox",
            "Usage: agy [OPTIONS] [PROMPT]",
            "Usage: agy acp [OPTIONS]",
            "usage: /opt/agy/bin/agy.exe chat",
            "usage: agy-cli [-h] {chat,acp} ...",
            "Usage: fake-acp <COMMAND>",
            "Usage:\n  agy [flags]",
        ] {
            assert!(is_usage_error(usage), "{usage}");
        }
        for other in [
            "",
            "Traceback (most recent call last):\nRuntimeError: network unreachable",
            "API usage: 100% of the daily quota",
            "usage limit reached; resets at 3:00 PM",
            "Authentication required: run agy login",
            "Usage: 100% of your daily quota used",
            "usage: 95% of quota [resets in 2h]",
            "Usage: daily limit reached",
            "Usage limit: 100%",
            "Error: quota exhausted\nUsage: 100% of your daily quota used",
            "Usage: exceeded for today, try again later",
            "Usage:\n  100% of your weekly quota",
        ] {
            assert!(!is_usage_error(other), "{other}");
        }
    }

    /// `initialize` answered with "method not found" means the agent has no
    /// ACP; any other error is a real failure that keeps its words.
    #[tokio::test(flavor = "current_thread")]
    async fn a_handshake_tells_a_missing_acp_from_a_real_failure() {
        for (code, message, unavailable) in [
            (-32_601, "Method not found", true),
            (-32_000, "Authentication required: run agy login", false),
        ] {
            let workspace = tempfile::tempdir().expect("tempdir");
            let (client, mut reader, mut writer) = acp_pair(workspace.path());
            let agent = tokio::spawn(async move {
                let initialize = next_frame(&mut reader).await;
                send_frame(
                    &mut writer,
                    json!({"jsonrpc": "2.0", "id": initialize["id"],
                        "error": {"code": code, "message": message}}),
                )
                .await;
                (reader, writer)
            });
            let result = super::handshake(&client, &policy()).await;
            let _keep = agent.await.expect("agent");
            match (result, unavailable) {
                (Err(HandshakeError::Unavailable(..)), true) => {}
                (Err(HandshakeError::Failed(error)), false) => {
                    assert!(error.to_string().contains(message), "{error}");
                }
                (other, _) => panic!("{code}: unexpected {other:?}"),
            }
        }
    }

    /// An agent that leaves before it answers is "no ACP" only when its
    /// stderr is a usage error; a crash keeps its traceback in the error.
    #[tokio::test(flavor = "current_thread")]
    async fn an_exit_before_initialize_is_classified_by_its_stderr() {
        for (lines, unavailable) in [
            (
                vec![
                    "error: unrecognized subcommand 'acp'",
                    "Usage: agy [OPTIONS]",
                ],
                true,
            ),
            (
                vec![
                    "Traceback (most recent call last):",
                    "OSError: cannot reach the network",
                ],
                false,
            ),
        ] {
            let workspace = tempfile::tempdir().expect("tempdir");
            let (client_write, agent_read) = tokio::io::duplex(64 * 1024);
            let (agent_write, client_read) = tokio::io::duplex(64 * 1024);
            let stderr = crate::acp::StderrRing::new();
            for line in &lines {
                stderr.push(line);
            }
            let client = AcpClient::start_for_test_with_stderr(
                AcpClientConfig::new("/usr/local/bin/fake-acp", workspace.path()),
                client_read,
                client_write,
                stderr,
            );
            // The agent is gone: its stdout closes without a reply.
            drop(agent_write);
            let result = super::handshake(&client, &policy()).await;
            drop(agent_read);
            match (result, unavailable) {
                (Err(HandshakeError::Unavailable(..)), true) => {}
                (Err(HandshakeError::Failed(error)), false) => {
                    assert!(error.to_string().contains("OSError"), "{error}");
                }
                (other, _) => panic!("{lines:?}: unexpected {other:?}"),
            }
        }
    }

    #[test]
    fn approval_decisions_choose_the_matching_option() {
        let options = vec![
            AcpPermissionOption {
                option_id: "allow".into(),
                name: "Allow".into(),
                kind: "allow_once".into(),
            },
            AcpPermissionOption {
                option_id: "deny".into(),
                name: "Deny".into(),
                kind: "reject_once".into(),
            },
        ];
        assert_eq!(
            select_permission_option(&options, ApprovalDecision::Approve, None).as_deref(),
            Some("allow")
        );
        assert_eq!(
            select_permission_option(&options, ApprovalDecision::Deny, None).as_deref(),
            Some("deny")
        );
        assert_eq!(
            select_permission_option(&options, ApprovalDecision::Cancel, None),
            None
        );

        let option = |id: &str, kind: &str| AcpPermissionOption {
            option_id: id.into(),
            name: id.into(),
            kind: kind.into(),
        };
        // The agent lists its lasting answers first.
        let options = vec![
            option("aa", "allow_always"),
            option("ao", "allow_once"),
            option("ra", "reject_always"),
            option("ro", "reject_once"),
        ];
        assert_eq!(
            select_permission_option(&options, ApprovalDecision::Approve, None).as_deref(),
            Some("ao")
        );
        assert_eq!(
            select_permission_option(&options, ApprovalDecision::Deny, None).as_deref(),
            Some("ro")
        );
        assert_eq!(
            select_permission_option(&options, ApprovalDecision::Approve, Some("aa")).as_deref(),
            Some("aa"),
            "the person chose it"
        );
        assert_eq!(
            select_permission_option(&options, ApprovalDecision::Deny, Some("aa")).as_deref(),
            Some("ro"),
            "a denial never allows, whatever option came with it"
        );
        assert_eq!(
            select_permission_option(&options, ApprovalDecision::Deny, Some("ra")).as_deref(),
            Some("ra")
        );
        assert_eq!(
            select_permission_option(&options, ApprovalDecision::Cancel, Some("ao")),
            None
        );
        let lasting = vec![option("ra", "reject_always"), option("aa", "allow_always")];
        assert_eq!(
            select_permission_option(&lasting, ApprovalDecision::Approve, None).as_deref(),
            Some("aa"),
            "the only way to approve"
        );
        assert_eq!(
            select_permission_option(&lasting, ApprovalDecision::Deny, None).as_deref(),
            Some("ra")
        );
        // An agent that sends no kinds is read by its ids, in its own order.
        let kindless = vec![option("approve", ""), option("reject", "")];
        assert_eq!(
            select_permission_option(&kindless, ApprovalDecision::Approve, None).as_deref(),
            Some("approve")
        );
    }

    #[test]
    fn an_unknown_model_error_names_the_agents_own_catalogue() {
        let policy = policy();
        let session = AcpSessionInfo::from_value(
            &json!({"models": {"availableModels": [{"modelId": "m-1", "name": "M"}]}}),
            "s-1",
        );
        assert_eq!(
            policy.unknown_model("nope", &session),
            "model `nope`; the agent offers: m-1"
        );
    }

    #[test]
    fn prompt_building_embeds_small_text_attachments() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let path = workspace.path().join("notes.md");
        std::fs::write(&path, "# Notes\n").expect("write");
        let capabilities = AgentCapabilities {
            embedded_context: true,
            ..AgentCapabilities::default()
        };
        let content = build_prompt(
            "read this",
            &[AttachmentRef {
                id: "blob-1".to_string().into(),
                path: path.clone(),
                media_type: "text/markdown".into(),
            }],
            &capabilities,
            HarnessKind::Acp,
        )
        .expect("prompt");
        assert!(matches!(&content[0], PromptContent::Text(text) if text == "read this"));
        assert!(matches!(
            &content[1],
            PromptContent::Resource { text: Some(body), .. } if body == "# Notes\n"
        ));
    }

    #[test]
    fn tool_updates_track_paths_and_status() {
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        let call = AcpToolCall::from_value(&json!({
            "toolCallId": "call-1",
            "name": "replace_file_content",
            "kind": "edit",
            "status": "in_progress",
            "title": "Edit src/lib.rs",
            "locations": [{"path": "/w/src/lib.rs", "line": 4}],
            "rawInput": {"path": "/w/src/lib.rs"}
        }));
        let event = tool_event(&call, &shared);
        match event {
            HarnessEvent::ToolCall { tool_call } => {
                assert_eq!(tool_call.name, "replace_file_content");
                assert_eq!(tool_call.status, ToolCallStatus::Running);
                assert_eq!(tool_call.summary, "Edit src/lib.rs");
                assert_eq!(tool_call.completed_at, None);
            }
            other => panic!("expected a tool call, got {other:?}"),
        }
        assert_eq!(lock(&shared).touched, vec!["/w/src/lib.rs"]);
        assert_eq!(lock(&shared).state, AgentState::Editing);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_rejected_send_does_not_clear_a_running_turns_stop() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            let cancel = next_frame(&mut reader).await;
            assert_eq!(cancel["method"], "session/cancel");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "end_turn"}}),
            )
            .await;
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: "first".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        session.interrupt().await.expect("stop");

        // A second prompt while one runs is rejected; that must not consume the
        // stop the running turn is waiting for.
        let rejected = session
            .send(UserInput {
                text: "second".into(),
                attachments: Vec::new(),
            })
            .await;
        assert!(rejected.is_err(), "a concurrent send is refused");

        assert_eq!(
            next_turn_status(&mut events).await,
            TurnStatus::Interrupted,
            "the running turn still honours the stop it was sent"
        );
        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    fn permission_request(id: u64) -> Value {
        json!({"jsonrpc": "2.0", "id": id, "method": "session/request_permission",
        "params": {"sessionId": "s-1",
            "toolCall": {"toolCallId": "t-1", "title": "Edit main.rs", "kind": "edit"},
            "options": [
                {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                {"optionId": "deny", "name": "Deny", "kind": "reject_once"}
            ]}})
    }

    async fn next_approval(events: &mut BoxStream<'static, HarnessEvent>) -> String {
        while let Some(event) = events.next().await {
            if let HarnessEvent::ApprovalRequested { approval_id, .. } = event {
                return approval_id;
            }
        }
        panic!("the event stream ended before the agent asked for permission");
    }

    fn is_cancelled_answer(frame: &Value, id: u64) -> bool {
        frame["id"] == id && frame["result"]["outcome"]["outcome"] == "cancelled"
    }

    /// Starts a session over `client` and sends one prompt.
    async fn prompted_session(
        client: &AcpClient,
        workspace: &Path,
    ) -> (Box<dyn HarnessSession>, BoxStream<'static, HarnessEvent>) {
        let mut session = AcpSession::start(client, &acp_spec(workspace), policy(), workspace)
            .await
            .expect("start session")
            .into_session();
        let events = session.events();
        session
            .send(UserInput {
                text: "edit main.rs".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        (session, events)
    }

    /// An agent blocked on a permission answer may never reach its cancel
    /// point: Stop answers the open request `cancelled` before
    /// `session/cancel`, and withdraws its card before the turn ends.
    #[tokio::test(flavor = "current_thread")]
    async fn stop_answers_open_permission_requests_cancelled_before_cancelling() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            send_frame(&mut writer, permission_request(900)).await;
            let answer = next_frame(&mut reader).await;
            assert!(is_cancelled_answer(&answer, 900), "{answer}");
            let cancel = next_frame(&mut reader).await;
            assert_eq!(cancel["method"], "session/cancel", "{cancel}");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "cancelled"}}),
            )
            .await;
            (reader, writer)
        });

        let (mut session, mut events) = prompted_session(&client, workspace.path()).await;
        let approval_id = next_approval(&mut events).await;
        session.interrupt().await.expect("stop");

        // The card comes down before the turn's end, in the stream's order.
        let mut withdrawn = false;
        loop {
            match events.next().await.expect("an event") {
                HarnessEvent::ApprovalWithdrawn { approval_id: id } => {
                    assert_eq!(id, approval_id);
                    withdrawn = true;
                }
                HarnessEvent::TurnCompleted { status, .. } => {
                    assert_eq!(status, TurnStatus::Interrupted);
                    break;
                }
                _ => {}
            }
        }
        assert!(
            withdrawn,
            "the cancelled card was withdrawn before the turn ended"
        );
        let _pipes = agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    /// The card is withdrawn as soon as Stop answers it, even while the agent
    /// takes its time to end the turn, and an Approve click that races the
    /// Stop is told the card was withdrawn: nothing reaches the agent.
    #[tokio::test(flavor = "current_thread")]
    async fn a_racing_approve_after_stop_is_withdrawn_while_the_turn_is_still_ending() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());
        let (finish_tx, finish_rx) = tokio::sync::oneshot::channel::<()>();

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            send_frame(&mut writer, permission_request(902)).await;
            let answer = next_frame(&mut reader).await;
            assert!(is_cancelled_answer(&answer, 902), "{answer}");
            let cancel = next_frame(&mut reader).await;
            assert_eq!(cancel["method"], "session/cancel", "{cancel}");
            // Completion is withheld until the test has clicked Approve.
            finish_rx.await.expect("finish");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "cancelled"}}),
            )
            .await;
            // Nothing else was written for the request: no `selected` answer.
            let mut line = String::new();
            let read =
                tokio::time::timeout(Duration::from_millis(200), reader.read_line(&mut line)).await;
            assert!(
                !matches!(read, Ok(Ok(n)) if n > 0),
                "a withdrawn request got a second answer: {line}"
            );
            (reader, writer)
        });

        let (mut session, mut events) = prompted_session(&client, workspace.path()).await;
        let approval_id = next_approval(&mut events).await;
        session.interrupt().await.expect("stop");
        loop {
            match tokio::time::timeout(Duration::from_secs(5), events.next())
                .await
                .expect("the withdrawal arrives while the turn is still running")
            {
                Some(HarnessEvent::ApprovalWithdrawn { approval_id: id }) => {
                    assert_eq!(id, approval_id);
                    break;
                }
                Some(HarnessEvent::TurnCompleted { .. }) | None => {
                    panic!("the turn ended before the card was withdrawn")
                }
                Some(_) => {}
            }
        }
        let late = session
            .respond_approval(&approval_id, ApprovalDecision::Approve, Some("allow"))
            .await;
        assert!(
            matches!(late, Err(HarnessError::Withdrawn { .. })),
            "{late:?}"
        );

        finish_tx.send(()).expect("finish the turn");
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Interrupted);
        let _pipes = agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    /// A request the agent sends while the Stop is under way belongs to the
    /// stopped prompt: it is answered `cancelled` once and never becomes a
    /// card someone could approve.
    #[tokio::test(flavor = "current_thread")]
    async fn a_permission_asked_during_stop_is_cancelled_and_never_shown() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            send_frame(&mut writer, permission_request(903)).await;
            let answer = next_frame(&mut reader).await;
            assert!(is_cancelled_answer(&answer, 903), "{answer}");
            // Asked again before it gets to its cancel point.
            send_frame(&mut writer, permission_request(904)).await;
            let mut cancels = 0;
            let mut answers = 0;
            while cancels == 0 || answers == 0 {
                let frame = next_frame(&mut reader).await;
                if frame["method"] == "session/cancel" {
                    cancels += 1;
                } else if is_cancelled_answer(&frame, 904) {
                    answers += 1;
                } else {
                    panic!("unexpected frame {frame}");
                }
            }
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "cancelled"}}),
            )
            .await;
            // Exactly once: nothing else arrives for it.
            let mut line = String::new();
            let read =
                tokio::time::timeout(Duration::from_millis(200), reader.read_line(&mut line)).await;
            assert!(
                !matches!(read, Ok(Ok(n)) if n > 0),
                "a request was answered twice: {line}"
            );
            (reader, writer)
        });

        let (mut session, mut events) = prompted_session(&client, workspace.path()).await;
        let first = next_approval(&mut events).await;
        session.interrupt().await.expect("stop");
        let mut asked = vec![first];
        loop {
            match events.next().await.expect("an event") {
                HarnessEvent::ApprovalRequested { approval_id, .. } => asked.push(approval_id),
                HarnessEvent::TurnCompleted { status, .. } => {
                    assert_eq!(status, TurnStatus::Interrupted);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(
            asked,
            vec!["903".to_owned()],
            "the late request never became a card"
        );
        let _pipes = agent.await.expect("agent");
        assert!(
            session
                .respond_approval("904", ApprovalDecision::Approve, Some("allow"))
                .await
                .is_err(),
            "the late request was never answerable"
        );
        session.shutdown().await.expect("shutdown");
    }

    /// A request still queued for the bridge when Stop cancelled its prompt
    /// is answered `cancelled` there instead of becoming a card.
    #[tokio::test(flavor = "current_thread")]
    async fn a_queued_permission_of_a_stopped_prompt_is_cancelled_by_the_bridge() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, _writer) = acp_pair(workspace.path());
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        lock(&shared).cancelled_through = 3;
        let (tx, rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let bridge = spawn_event_bridge(
            client,
            rx,
            out_tx,
            shared.clone(),
            Arc::new(AtomicBool::new(false)),
            policy(),
            None,
        );
        let request = |id: u64, generation: u64| AcpEvent::PermissionRequest {
            request_id: json!(id),
            request: AcpPermissionRequest::from_value(&permission_request(id)["params"]),
            generation,
        };
        tx.send(request(905, 3)).await.expect("queued request");
        tx.send(request(906, 4))
            .await
            .expect("next prompt's request");

        let answer = next_frame(&mut reader).await;
        assert!(is_cancelled_answer(&answer, 905), "{answer}");
        match out_rx.recv().await.expect("an event") {
            HarnessEvent::ApprovalRequested { approval_id, .. } => {
                assert_eq!(
                    approval_id, "906",
                    "only the next prompt's request is shown"
                );
            }
            other => panic!("unexpected event {other:?}"),
        }
        let pending = lock(&shared).pending.keys().cloned().collect::<Vec<_>>();
        assert_eq!(pending, vec!["906".to_owned()]);
        bridge.abort();
    }

    /// A session shut down while the agent waits on a permission answer
    /// tells the agent `cancelled` and withdraws the card.
    #[tokio::test(flavor = "current_thread")]
    async fn shutdown_answers_open_permission_requests_cancelled() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            send_frame(&mut writer, permission_request(901)).await;
            let answer = next_frame(&mut reader).await;
            assert!(is_cancelled_answer(&answer, 901), "{answer}");
        });

        let (mut session, mut events) = prompted_session(&client, workspace.path()).await;
        let approval_id = next_approval(&mut events).await;
        session.shutdown().await.expect("shutdown");
        tokio::time::timeout(Duration::from_secs(10), agent)
            .await
            .expect("the agent heard the answer")
            .expect("agent");
        let mut withdrawn = Vec::new();
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(200), events.next()).await
        {
            if let HarnessEvent::ApprovalWithdrawn { approval_id } = event {
                withdrawn.push(approval_id);
            }
        }
        assert_eq!(withdrawn, vec![approval_id]);
    }

    /// The daemon refuses a settled turn's request itself (ADR-196) and then
    /// shuts the session down. The refusal only queued its `cancelled`
    /// answer, so the shutdown must let the writer finish it before closing
    /// the agent's stdin, even when the agent is slow to read.
    #[tokio::test(flavor = "current_thread")]
    async fn shutdown_writes_an_answer_queued_before_it_even_through_a_slow_pipe() {
        let workspace = tempfile::tempdir().expect("tempdir");
        // A pipe smaller than one answer: the writer blocks until the agent
        // reads.
        let (client_write, agent_read) = tokio::io::duplex(64);
        let (mut writer, client_read) = tokio::io::duplex(64 * 1024);
        let client = AcpClient::start_for_test(
            AcpClientConfig::new("/usr/local/bin/fake-acp", workspace.path()),
            client_read,
            client_write,
        );
        let mut reader = BufReader::new(agent_read);
        let (asked_tx, asked_rx) = tokio::sync::oneshot::channel::<()>();
        let (shut_tx, shut_rx) = tokio::sync::oneshot::channel::<()>();

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            send_frame(&mut writer, permission_request(907)).await;
            asked_tx.send(()).expect("asked");
            // Stall while the refusal and the shutdown run.
            shut_rx.await.expect("shutdown started");
            tokio::time::sleep(Duration::from_millis(300)).await;
            let answer = next_frame(&mut reader).await;
            assert!(is_cancelled_answer(&answer, 907), "{answer}");
        });

        let (mut session, mut events) = prompted_session(&client, workspace.path()).await;
        asked_rx.await.expect("the agent asked");
        let approval_id = next_approval(&mut events).await;
        // The daemon's refusal of a settled turn's request.
        session
            .respond_approval(&approval_id, ApprovalDecision::Cancel, None)
            .await
            .expect("the refusal is queued");
        shut_tx.send(()).expect("shutting down");
        session.shutdown().await.expect("shutdown");
        tokio::time::timeout(Duration::from_secs(10), agent)
            .await
            .expect("the agent heard the answer before stdin closed")
            .expect("agent");
    }

    #[test]
    fn prompt_building_embeds_utf16_text_attachments() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let path = workspace.path().join("notes.txt");
        let mut encoded = vec![0xFF, 0xFE];
        for unit in "Über notes\n".encode_utf16() {
            encoded.extend_from_slice(&unit.to_le_bytes());
        }
        std::fs::write(&path, encoded).expect("write");
        let capabilities = AgentCapabilities {
            embedded_context: true,
            ..AgentCapabilities::default()
        };
        let content = build_prompt(
            "",
            &[attachment(&path, "text/plain")],
            &capabilities,
            HarnessKind::Antigravity,
        )
        .expect("prompt");
        assert!(
            matches!(
                &content[0],
                PromptContent::Resource { text: Some(body), .. } if body == "Über notes\n"
            ),
            "the UTF-16 body must be embedded, got {content:?}"
        );
    }

    /// A thought is not shown, but it keeps the turn's request window open
    /// with a throttled proof of life (ADR-201).
    #[test]
    fn a_thought_is_reported_as_progress_at_most_once_per_interval() {
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        let update = AcpUpdate::AgentThoughtChunk {
            content: vec![crate::acp::AcpContentChunk {
                kind: "text".into(),
                text: Some("weighing it up".into()),
                mime_type: None,
                raw: json!({"type": "text", "text": "weighing it up"}),
            }],
        };
        assert_eq!(map_update(&update, &shared), vec![HarnessEvent::Progress]);
        assert!(map_update(&update, &shared).is_empty());
        assert_eq!(lock(&shared).state, AgentState::Thinking);
    }

    #[test]
    fn a_plan_update_becomes_a_plan_event() {
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        let update = AcpUpdate::Plan {
            entries: vec![
                crate::acp::PlanEntry {
                    content: "Read the failing test".into(),
                    priority: "high".into(),
                    status: "completed".into(),
                },
                crate::acp::PlanEntry {
                    content: "Fix the race".into(),
                    priority: "medium".into(),
                    status: "in_progress".into(),
                },
            ],
        };
        let events = map_update(&update, &shared);
        match events.as_slice() {
            [HarnessEvent::Plan { entries }] => {
                assert_eq!(entries.len(), 2);
                assert_eq!(entries[1].content, "Fix the race");
                assert_eq!(entries[1].status, "in_progress");
                assert_eq!(entries[1].priority, "medium");
            }
            other => panic!("expected one plan event, got {other:?}"),
        }
        assert_eq!(lock(&shared).state, AgentState::Thinking);
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_restart_without_load_session_starts_fresh_and_reports_the_new_id() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            assert_eq!(initialize["method"], "initialize");
            // No `agentCapabilities.loadSession`: this agent cannot resume.
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
            )
            .await;
            let new_session = next_frame(&mut reader).await;
            assert_eq!(
                new_session["method"], "session/new",
                "a stored id the agent cannot load must start over, not fail"
            );
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": new_session["id"], "result": {"sessionId": "s-new"}}),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.resume_id = Some("s-old".into());
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("start session")
            .into_session();
        let mut events = session.events();
        match events.next().await.expect("session started") {
            HarnessEvent::SessionStarted { session_id } => {
                assert_eq!(
                    session_id, "s-new",
                    "the fresh session id replaces the stored one"
                );
            }
            other => panic!("unexpected first event {other:?}"),
        }
        drop(events);
        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    /// An agent whose stdin is gone is a definite pre-write failure: the
    /// prompt frame never reached it, so the daemon can put the message back.
    #[tokio::test(flavor = "current_thread")]
    async fn a_closed_writer_is_a_definite_pre_write_failure() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());
        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
        });

        let spec = acp_spec(workspace.path());
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("start session")
            .into_session();
        let mut events = session.events();
        match events.next().await.expect("session started") {
            HarnessEvent::SessionStarted { .. } => {}
            other => panic!("unexpected first event {other:?}"),
        }
        // The agent task owns both ends; it drops them when the handshake is
        // done, closing the client's writer.
        agent.await.expect("agent");

        let error = session
            .send(UserInput {
                text: "hello".into(),
                attachments: Vec::new(),
            })
            .await
            .expect_err("the writer is gone");
        assert!(
            matches!(error, HarnessError::NotSent { .. }),
            "a frame the writer never accepted is not an uncertain transport failure: {error:?}"
        );
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_resume_only_agent_continues_with_session_resume() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            assert_eq!(initialize["method"], "initialize");
            // `resume` without `load`: the agent can continue a conversation
            // but cannot replay one.
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": initialize["id"],
                    "result": {
                        "protocolVersion": 1,
                        "agentCapabilities": {"sessionCapabilities": {"resume": {}}}
                    }
                }),
            )
            .await;
            let resume = next_frame(&mut reader).await;
            assert_eq!(
                resume["method"], "session/resume",
                "the method the agent advertises, not session/load"
            );
            assert_eq!(resume["params"]["sessionId"], "s-old");
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": resume["id"],
                    "result": {
                        "sessionId": "s-old",
                        "modes": {
                            "currentModeId": "default",
                            "availableModes": [{"id": "default", "name": "Default"}]
                        }
                    }
                }),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.resume_id = Some("s-old".into());
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("start session")
            .into_session();
        let mut events = session.events();
        match events.next().await.expect("session started") {
            HarnessEvent::SessionStarted { session_id } => assert_eq!(session_id, "s-old"),
            other => panic!("unexpected first event {other:?}"),
        }
        drop(events);
        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    /// A resumed ACP session keeps the model the agent restored. The controls
    /// must report that model so the daemon can show what the session really
    /// runs instead of the `default` alias the thread asked for.
    #[tokio::test(flavor = "current_thread")]
    async fn a_resumed_session_reports_the_model_the_agent_restored() {
        check_restored_model("default", true).await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn resume_accepts_the_exact_running_model_after_it_was_delisted() {
        check_restored_model("m-restored", false).await;
    }

    async fn check_restored_model(requested: &str, listed: bool) {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            assert_eq!(initialize["method"], "initialize");
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": initialize["id"],
                    "result": {
                        "protocolVersion": 1,
                        "agentCapabilities": {"loadSession": true}
                    }
                }),
            )
            .await;
            let load = next_frame(&mut reader).await;
            assert_eq!(load["method"], "session/load");
            assert_eq!(load["params"]["sessionId"], "s-old");
            // The conversation was on `m-restored`; the reply names it as the
            // current selection, even if it can no longer be picked.
            let mut models = vec![json!({"modelId": "m-default", "name": "Default"})];
            if listed {
                models.push(json!({"modelId": "m-restored", "name": "Restored"}));
            }
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": load["id"],
                    "result": {
                        "sessionId": "s-old",
                        "models": {
                            "availableModels": models,
                            "currentModelId": "m-restored"
                        },
                        "modes": {
                            "currentModeId": "default",
                            "availableModes": [{"id": "default", "name": "Default"}]
                        }
                    }
                }),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.model = requested.into();
        spec.resume_id = Some("s-old".into());
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("start the resumed session")
            .into_session();
        let mut events = session.events();
        match events.next().await.expect("session started") {
            HarnessEvent::SessionStarted { session_id } => assert_eq!(session_id, "s-old"),
            other => panic!("unexpected first event {other:?}"),
        }
        drop(events);
        agent.await.expect("agent");

        let controls = session.controls().expect("the agent named a catalogue");
        assert_eq!(
            controls.current_model.as_deref(),
            Some("m-restored"),
            "the session says which model it is really running"
        );
        assert!(
            controls.resumes,
            "an agent that loads sessions resumes this one"
        );
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_generic_agent_prefers_its_config_options_catalogue() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
            )
            .await;
            let new_session = next_frame(&mut reader).await;
            assert_eq!(new_session["method"], "session/new");
            // Both catalogues, disagreeing: the legacy one lists "legacy", the
            // v1 config option lists "v1-model".
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": new_session["id"],
                    "result": {
                        "sessionId": "s-1",
                        "models": {
                            "availableModels": [{"modelId": "legacy", "name": "Legacy"}],
                            "currentModelId": "legacy"
                        },
                        "configOptions": [{
                            "id": "model",
                            "name": "Model",
                            "category": "model",
                            "type": "select",
                            "currentValue": "legacy",
                            "options": [
                                {"value": "legacy", "name": "Legacy"},
                                {"value": "v1-model", "name": "V1"}
                            ]
                        }]
                    }
                }),
            )
            .await;

            let model = next_frame(&mut reader).await;
            assert_eq!(
                model["method"], "session/set_config_option",
                "the catalogue the agent offered through configOptions is selected with the config RPC"
            );
            assert_eq!(model["params"]["configId"], "model");
            assert_eq!(model["params"]["value"], "v1-model");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": model["id"], "result": {}}),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.model = "v1-model".into();
        let policy = AcpSessionPolicy {
            config_options_first: true,
            ..policy()
        };
        let mut session = AcpSession::start(&client, &spec, policy, workspace.path())
            .await
            .expect("start session")
            .into_session();
        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn config_options_select_models_and_modes_with_set_config_option() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
            )
            .await;
            let new_session = next_frame(&mut reader).await;
            assert_eq!(new_session["method"], "session/new");
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": new_session["id"],
                    "result": {
                        "sessionId": "s-1",
                        "configOptions": [
                            {
                                "id": "model",
                                "name": "Model",
                                "category": "model",
                                "type": "select",
                                "currentValue": "m1",
                                "options": [
                                    {"value": "m1", "name": "One"},
                                    {"value": "m2", "name": "Two"}
                                ]
                            },
                            {
                                "id": "mode",
                                "name": "Mode",
                                "category": "mode",
                                "type": "select",
                                "currentValue": "other",
                                "options": [
                                    {"value": "default", "name": "Default"},
                                    {"value": "other", "name": "Other"}
                                ]
                            }
                        ]
                    }
                }),
            )
            .await;

            let model = next_frame(&mut reader).await;
            assert_eq!(model["method"], "session/set_config_option");
            assert_eq!(model["params"]["configId"], "model");
            assert_eq!(model["params"]["value"], "m2");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": model["id"], "result": {}}),
            )
            .await;

            let mode = next_frame(&mut reader).await;
            assert_eq!(mode["method"], "session/set_config_option");
            assert_eq!(mode["params"]["configId"], "mode");
            assert_eq!(mode["params"]["value"], "default");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": mode["id"], "result": {}}),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.model = "m2".into();
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("start session")
            .into_session();
        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    /// A v1 `configOptions` list with a model select and a thought-level
    /// select offering `levels`.
    fn model_and_levels(model: &str, levels: &[&str]) -> Value {
        json!([
            {
                "id": "model",
                "name": "Model",
                "category": "model",
                "type": "select",
                "currentValue": model,
                "options": [
                    {"value": "m1", "name": "One"},
                    {"value": "m2", "name": "Two"}
                ]
            },
            {
                "id": "thought",
                "name": "Thinking",
                "category": "thought_level",
                "type": "select",
                "currentValue": levels[0],
                "options": levels
                    .iter()
                    .map(|level| json!({"value": level, "name": level}))
                    .collect::<Vec<_>>()
            }
        ])
    }

    /// Answers `initialize` and `session/new` with `config` as the session's
    /// option list.
    async fn open_with_config(
        reader: &mut BufReader<tokio::io::DuplexStream>,
        writer: &mut tokio::io::DuplexStream,
        result: Value,
    ) {
        let initialize = next_frame(reader).await;
        send_frame(
            writer,
            json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
        )
        .await;
        let new_session = next_frame(reader).await;
        assert_eq!(new_session["method"], "session/new");
        send_frame(
            writer,
            json!({"jsonrpc": "2.0", "id": new_session["id"], "result": result}),
        )
        .await;
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_model_switch_reply_updates_the_thinking_levels() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            open_with_config(
                &mut reader,
                &mut writer,
                json!({
                    "sessionId": "s-1",
                    "configOptions": model_and_levels("m1", &["low", "medium", "high"])
                }),
            )
            .await;
            let model = next_frame(&mut reader).await;
            assert_eq!(model["method"], "session/set_config_option");
            assert_eq!(model["params"]["value"], "m2");
            // The agent answers with its full updated list: m2 offers fewer
            // thinking levels.
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": model["id"],
                    "result": {"configOptions": model_and_levels("m2", &["low", "high"])}
                }),
            )
            .await;
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        assert_eq!(
            session.controls().expect("controls").efforts,
            vec!["low", "medium", "high"]
        );
        assert!(
            !session.controls().expect("controls").resumes,
            "an agent without load or resume starts afresh"
        );
        session.set_model("m2").await.expect("switch model");
        agent.await.expect("agent");

        let controls = session.controls().expect("controls");
        assert_eq!(controls.current_model.as_deref(), Some("m2"));
        assert_eq!(
            controls.efforts,
            vec!["low", "high"],
            "the controls offer what the new model offers"
        );
        let refused = session
            .set_reasoning_effort(Some("medium"))
            .await
            .expect_err("m2 dropped medium");
        assert!(
            matches!(&refused, HarnessError::Unsupported { feature, .. } if feature.contains("low, high")),
            "the refusal names the new list: {refused:?}"
        );
        session.shutdown().await.expect("shutdown");
    }

    /// Starts a session that selects `m2` and asks for `effort`, where `m1`
    /// (the agent's default) offers low/high and `m2` offers `m2_levels`.
    /// Returns the start's outcome and the effort selection the agent saw, if
    /// any (`expect_effort` says whether one should come).
    async fn start_m2_with_effort(
        effort: &str,
        m2_levels: &'static [&'static str],
        expect_effort: bool,
    ) -> (Result<Box<dyn HarnessSession>, HarnessError>, Option<Value>) {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            open_with_config(
                &mut reader,
                &mut writer,
                json!({
                    "sessionId": "s-1",
                    "configOptions": model_and_levels("m1", &["low", "high"])
                }),
            )
            .await;
            let model = next_frame(&mut reader).await;
            assert_eq!(model["method"], "session/set_config_option");
            assert_eq!(model["params"]["configId"], "model");
            assert_eq!(model["params"]["value"], "m2");
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": model["id"],
                    "result": {"configOptions": model_and_levels("m2", m2_levels)}
                }),
            )
            .await;
            if !expect_effort {
                return None;
            }
            let effort = next_frame(&mut reader).await;
            assert_eq!(effort["method"], "session/set_config_option");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": effort["id"], "result": {}}),
            )
            .await;
            Some(effort["params"].clone())
        });

        let mut spec = acp_spec(workspace.path());
        spec.model = "m2".into();
        spec.reasoning_effort = Some(effort.into());
        let started = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .map(StartedAcpSession::into_session);
        let seen = agent.await.expect("agent");
        (started, seen)
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_start_effort_is_checked_against_the_selected_models_levels() {
        // Only the selected model offers `max`: the start honours it.
        let (started, seen) = start_m2_with_effort("max", &["low", "high", "max"], true).await;
        let mut session = started.expect("m2 offers max");
        let seen = seen.expect("an effort selection");
        assert_eq!(seen["configId"], "thought");
        assert_eq!(seen["value"], "max");
        let controls = session.controls().expect("controls");
        assert_eq!(controls.current_model.as_deref(), Some("m2"));
        assert_eq!(controls.efforts, vec!["low", "high", "max"]);
        session.shutdown().await.expect("shutdown");

        // The selected model dropped `high`: the start is refused with the
        // levels the agent offers now, and no effort is sent.
        let (started, seen) = start_m2_with_effort("high", &["low", "max"], false).await;
        let error = started.err().expect("m2 dropped high");
        assert!(
            matches!(&error, HarnessError::Unsupported { feature, .. } if feature.contains("low, max")),
            "the refusal names the new list: {error:?}"
        );
        assert!(seen.is_none());
    }

    /// A `config_option_update` notification carrying `config`.
    fn config_update(config: Value) -> Value {
        json!({
            "jsonrpc": "2.0",
            "method": "session/update",
            "params": {
                "sessionId": "s-1",
                "update": {"sessionUpdate": "config_option_update", "configOptions": config}
            }
        })
    }

    /// Polls the controls until `efforts` are on offer (the reader runs on its
    /// own task), failing after a bounded wait.
    async fn wait_for_efforts(session: &dyn HarnessSession, efforts: &[&str]) {
        for _ in 0..400 {
            if session.controls().expect("controls").efforts == efforts {
                return;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        panic!(
            "the controls never offered {efforts:?}: {:?}",
            session.controls().expect("controls").efforts
        );
    }

    /// Waits for the session to report that its controls changed.
    async fn next_controls_changed(events: &mut BoxStream<'static, HarnessEvent>) {
        let wait = async {
            while let Some(event) = events.next().await {
                if event == HarnessEvent::ControlsChanged {
                    return;
                }
            }
            panic!("the event stream ended first");
        };
        tokio::time::timeout(Duration::from_secs(5), wait)
            .await
            .expect("a controls-changed event");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_reply_newer_than_a_queued_update_wins() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            open_with_config(
                &mut reader,
                &mut writer,
                json!({
                    "sessionId": "s-1",
                    "configOptions": model_and_levels("m1", &["low", "high"])
                }),
            )
            .await;
            let model = next_frame(&mut reader).await;
            assert_eq!(model["params"]["value"], "m2");
            // The agent announces an intermediate list, then answers with the
            // final one: the answer is newer.
            send_frame(
                &mut writer,
                config_update(model_and_levels("m1", &["stale"])),
            )
            .await;
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": model["id"],
                    "result": {"configOptions": model_and_levels("m2", &["low", "max"])}
                }),
            )
            .await;
            (reader, writer)
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let mut events = session.events();
        session.set_model("m2").await.expect("switch model");
        let _agent_io = agent.await.expect("agent");
        assert_eq!(
            session.controls().expect("controls").efforts,
            vec!["low", "max"]
        );

        // The bridge delivers the older announcement afterwards; it must not
        // put the stale list back.
        next_controls_changed(&mut events).await;
        let controls = session.controls().expect("controls");
        assert_eq!(controls.efforts, vec!["low", "max"]);
        assert_eq!(controls.current_model.as_deref(), Some("m2"));
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_update_after_a_reply_wins() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            open_with_config(
                &mut reader,
                &mut writer,
                json!({
                    "sessionId": "s-1",
                    "configOptions": model_and_levels("m1", &["low", "high"])
                }),
            )
            .await;
            let model = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": model["id"],
                    "result": {"configOptions": model_and_levels("m2", &["low"])}
                }),
            )
            .await;
            send_frame(
                &mut writer,
                config_update(model_and_levels("m2", &["low", "ultra"])),
            )
            .await;
            (reader, writer)
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let mut events = session.events();
        session.set_model("m2").await.expect("switch model");
        let _agent_io = agent.await.expect("agent");
        next_controls_changed(&mut events).await;
        wait_for_efforts(session.as_ref(), &["low", "ultra"]).await;
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_announced_list_decides_which_effort_is_accepted() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let (announce_tx, announce_rx) = tokio::sync::oneshot::channel::<()>();
        let agent = tokio::spawn(async move {
            open_with_config(
                &mut reader,
                &mut writer,
                json!({
                    "sessionId": "s-1",
                    "configOptions": model_and_levels("m1", &["low", "high"])
                }),
            )
            .await;
            announce_rx.await.expect("announce");
            send_frame(
                &mut writer,
                config_update(model_and_levels("m1", &["low", "max"])),
            )
            .await;
            let effort = next_frame(&mut reader).await;
            assert_eq!(effort["method"], "session/set_config_option");
            assert_eq!(effort["params"]["configId"], "thought");
            assert_eq!(effort["params"]["value"], "max");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": effort["id"], "result": {}}),
            )
            .await;
            (reader, writer)
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        announce_tx.send(()).expect("agent waiting");
        wait_for_efforts(session.as_ref(), &["low", "max"]).await;

        let refused = session
            .set_reasoning_effort(Some("high"))
            .await
            .expect_err("the agent dropped high");
        assert!(
            matches!(&refused, HarnessError::Unsupported { feature, .. } if feature.contains("low, max")),
            "the refusal names the announced list: {refused:?}"
        );
        session
            .set_reasoning_effort(Some("max"))
            .await
            .expect("the agent now offers max");
        let _agent_io = agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
        // Like its siblings, the effort switch refuses a shut-down session
        // instead of writing to it.
        assert!(matches!(
            session.set_reasoning_effort(Some("low")).await,
            Err(HarnessError::Transport { .. })
        ));
    }

    /// A thought-level option offering `levels`, as one `configOptions` list.
    fn levels_only(levels: &[&str]) -> Value {
        json!([{
            "id": "thought",
            "category": "thought_level",
            "type": "select",
            "currentValue": levels[0],
            "options": levels.iter().map(|level| json!({"value": level})).collect::<Vec<_>>()
        }])
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_effort_is_sent_back_in_the_agents_own_spelling() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            open_with_config(
                &mut reader,
                &mut writer,
                json!({"sessionId": "s-1", "configOptions": levels_only(&["low", " high "])}),
            )
            .await;
            let mut sent = Vec::new();
            for _ in 0..2 {
                let effort = next_frame(&mut reader).await;
                assert_eq!(effort["method"], "session/set_config_option");
                sent.push(effort["params"]["value"].clone());
                send_frame(
                    &mut writer,
                    json!({"jsonrpc": "2.0", "id": effort["id"], "result": {}}),
                )
                .await;
            }
            sent
        });

        let mut spec = acp_spec(workspace.path());
        spec.reasoning_effort = Some("HIGH".into());
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("start session")
            .into_session();
        // The level is shown and matched trimmed...
        assert_eq!(
            session.controls().expect("controls").efforts,
            vec!["low", "high"]
        );
        session
            .set_reasoning_effort(Some("high"))
            .await
            .expect("switch in place");
        // ...but the agent gets its own value back, at start and in place.
        assert_eq!(
            agent.await.expect("agent"),
            vec![json!(" high "), json!(" high ")]
        );
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_load_reply_without_options_keeps_an_announced_list() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": initialize["id"],
                    "result": {"protocolVersion": 1, "agentCapabilities": {"loadSession": true}}
                }),
            )
            .await;
            let load = next_frame(&mut reader).await;
            assert_eq!(load["method"], "session/load");
            // The agent restores its options with an announcement, then
            // answers the load with no list of its own.
            send_frame(&mut writer, config_update(levels_only(&["low", "max"]))).await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": load["id"], "result": {}}),
            )
            .await;
            let effort = next_frame(&mut reader).await;
            assert_eq!(effort["method"], "session/set_config_option");
            assert_eq!(effort["params"]["value"], "max");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": effort["id"], "result": {}}),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.resume_id = Some("s-1".into());
        // The reply names no modes; only full access needs no confirmation.
        spec.runtime_mode = RuntimeMode::FullAccess;
        spec.reasoning_effort = Some("max".into());
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("the announced list offers max")
            .into_session();
        agent.await.expect("agent");
        assert_eq!(
            session.controls().expect("controls").efforts,
            vec!["low", "max"]
        );
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_switch_reply_without_options_keeps_an_announced_list() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            open_with_config(
                &mut reader,
                &mut writer,
                json!({
                    "sessionId": "s-1",
                    "configOptions": model_and_levels("m1", &["low", "high"])
                }),
            )
            .await;
            let model = next_frame(&mut reader).await;
            assert_eq!(model["params"]["value"], "m2");
            send_frame(
                &mut writer,
                config_update(model_and_levels("m2", &["low", "max"])),
            )
            .await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": model["id"], "result": {}}),
            )
            .await;
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        session.set_model("m2").await.expect("switch model");
        agent.await.expect("agent");
        assert_eq!(
            session.controls().expect("controls").efforts,
            vec!["low", "max"]
        );
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_update_before_a_legacy_model_reply_is_checked_at_start() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            open_with_config(
                &mut reader,
                &mut writer,
                json!({
                    "sessionId": "s-1",
                    "models": {
                        "availableModels": [
                            {"modelId": "a", "name": "A"},
                            {"modelId": "b", "name": "B"}
                        ],
                        "currentModelId": "a"
                    },
                    "configOptions": [{
                        "id": "thought",
                        "category": "thought_level",
                        "type": "select",
                        "currentValue": "low",
                        "options": [{"value": "low"}, {"value": "high"}]
                    }]
                }),
            )
            .await;
            let model = next_frame(&mut reader).await;
            assert_eq!(model["method"], "session/set_model");
            // Model b offers other levels; the agent says so before it
            // answers the legacy call, whose reply carries no list.
            send_frame(
                &mut writer,
                config_update(json!([{
                    "id": "thought",
                    "category": "thought_level",
                    "type": "select",
                    "currentValue": "low",
                    "options": [{"value": "low"}, {"value": "max"}]
                }])),
            )
            .await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": model["id"], "result": {}}),
            )
            .await;
            let effort = next_frame(&mut reader).await;
            assert_eq!(effort["params"]["value"], "max");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": effort["id"], "result": {}}),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.model = "b".into();
        spec.reasoning_effort = Some("max".into());
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("b offers max")
            .into_session();
        agent.await.expect("agent");
        let controls = session.controls().expect("controls");
        assert_eq!(controls.current_model.as_deref(), Some("b"));
        assert_eq!(controls.efforts, vec!["low", "max"]);
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_config_option_update_changes_the_thinking_levels() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let (announce_tx, announce_rx) = tokio::sync::oneshot::channel::<()>();
        let agent = tokio::spawn(async move {
            open_with_config(
                &mut reader,
                &mut writer,
                json!({
                    "sessionId": "s-1",
                    "configOptions": model_and_levels("m1", &["low", "high"])
                }),
            )
            .await;
            announce_rx.await.expect("announce");
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "s-1",
                        "update": {
                            "sessionUpdate": "config_option_update",
                            "configOptions": model_and_levels("m1", &["minimal", "low", "high", "xhigh"])
                        }
                    }
                }),
            )
            .await;
            (reader, writer)
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        assert_eq!(
            session.controls().expect("controls").efforts,
            vec!["low", "high"]
        );
        announce_tx.send(()).expect("agent waiting");
        let _agent_io = agent.await.expect("agent");

        // The update arrives outside any turn; the bridge keeps it anyway.
        let mut efforts = Vec::new();
        for _ in 0..200 {
            efforts = session.controls().expect("controls").efforts;
            if efforts.len() == 4 {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        assert_eq!(efforts, vec!["minimal", "low", "high", "xhigh"]);
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_config_refresh_keeps_a_legacy_model_selection() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let levels = |current: &str| {
            json!([{
                "id": "thought",
                "category": "thought_level",
                "type": "select",
                "currentValue": current,
                "options": [
                    {"value": "low", "name": "Low"},
                    {"value": "high", "name": "High"},
                    {"value": "max", "name": "Max"}
                ]
            }])
        };
        let opening = levels("low");
        let after = levels("high");
        let agent = tokio::spawn(async move {
            open_with_config(
                &mut reader,
                &mut writer,
                json!({
                    "sessionId": "s-1",
                    "models": {
                        "availableModels": [
                            {"modelId": "a", "name": "A"},
                            {"modelId": "b", "name": "B"}
                        ],
                        "currentModelId": "a"
                    },
                    "configOptions": opening
                }),
            )
            .await;
            let model = next_frame(&mut reader).await;
            assert_eq!(model["method"], "session/set_model");
            assert_eq!(model["params"]["modelId"], "b");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": model["id"], "result": {}}),
            )
            .await;
            let effort = next_frame(&mut reader).await;
            assert_eq!(effort["method"], "session/set_config_option");
            assert_eq!(effort["params"]["value"], "high");
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": effort["id"],
                    "result": {"configOptions": after}
                }),
            )
            .await;
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        session.set_model("b").await.expect("switch model");
        session
            .set_reasoning_effort(Some("high"))
            .await
            .expect("switch effort");
        agent.await.expect("agent");

        let controls = session.controls().expect("controls");
        assert_eq!(
            controls.current_model.as_deref(),
            Some("b"),
            "the refresh does not revert to the opening reply's model"
        );
        assert_eq!(
            controls.models.as_deref(),
            Some(&["a".to_string(), "b".to_string()][..])
        );
        assert_eq!(controls.efforts, vec!["low", "high", "max"]);
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_start_time_model_selection_is_what_the_controls_report() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
            )
            .await;
            let new_session = next_frame(&mut reader).await;
            assert_eq!(new_session["method"], "session/new");
            // The agent opened on `m-1`; the thread asked for `m-2`.
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": new_session["id"],
                    "result": {
                        "sessionId": "s-1",
                        "models": {
                            "availableModels": [
                                {"modelId": "m-1", "name": "M one"},
                                {"modelId": "m-2", "name": "M two"}
                            ],
                            "currentModelId": "m-1"
                        }
                    }
                }),
            )
            .await;

            let model = next_frame(&mut reader).await;
            assert_eq!(model["method"], "session/set_model");
            assert_eq!(model["params"]["modelId"], "m-2");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": model["id"], "result": {}}),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.model = "m-2".into();
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("start session")
            .into_session();
        agent.await.expect("agent");

        let controls = session.controls().expect("the agent named a catalogue");
        assert_eq!(
            controls.current_model.as_deref(),
            Some("m-2"),
            "the controls name the model the start selected, not the one the agent opened on"
        );
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn adapter_mode_ids_are_mapped_at_start_and_in_place() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
            )
            .await;
            let new_session = next_frame(&mut reader).await;
            assert_eq!(new_session["method"], "session/new");
            // The agent names its own ids, not rein's `accept-edits`/`auto`.
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": new_session["id"],
                    "result": {
                        "sessionId": "s-1",
                        "modes": {
                            "currentModeId": "architect",
                            "availableModes": [
                                {"id": "architect", "name": "Architect"},
                                {"id": "acceptEdits", "name": "Accept edits"},
                                {"id": "bypassPermissions", "name": "Bypass"}
                            ]
                        }
                    }
                }),
            )
            .await;

            let start = next_frame(&mut reader).await;
            assert_eq!(
                start["method"], "session/set_mode",
                "a session created in full access asks for the agent's own id"
            );
            assert_eq!(start["params"]["sessionId"], "s-1");
            assert_eq!(start["params"]["modeId"], "bypassPermissions");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": start["id"], "result": {}}),
            )
            .await;

            let switch = next_frame(&mut reader).await;
            assert_eq!(switch["method"], "session/set_mode");
            assert_eq!(switch["params"]["sessionId"], "s-1");
            assert_eq!(switch["params"]["modeId"], "acceptEdits");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": switch["id"], "result": {}}),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.runtime_mode = RuntimeMode::FullAccess;
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("start session")
            .into_session();

        let modes = session
            .controls()
            .expect("the agent advertised its modes")
            .modes;
        assert!(
            modes.contains(&RuntimeMode::AutoAcceptEdits)
                && modes.contains(&RuntimeMode::FullAccess),
            "adapter ids map onto rein's modes: {modes:?}"
        );
        session
            .set_runtime_mode(RuntimeMode::AutoAcceptEdits)
            .await
            .expect("switch in place through the mapped id");
        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn an_advertised_mode_that_maps_to_none_is_refused_at_start() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
            )
            .await;
            let new_session = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": new_session["id"],
                    "result": {
                        "sessionId": "s-1",
                        "modes": {
                            "currentModeId": "code",
                            "availableModes": [
                                {"id": "code", "name": "Code"},
                                {"id": "architect", "name": "Architect"}
                            ]
                        }
                    }
                }),
            )
            .await;
        });

        let spec = acp_spec(workspace.path());
        let error = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .err()
            .expect("no advertised mode is rein's approval mode");
        agent.await.expect("agent");
        match error {
            HarnessError::Unsupported { feature, .. } => {
                assert!(
                    feature.contains("code"),
                    "the refusal names the catalogue: {feature}"
                );
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    /// A resumed session that names no modes cannot prove its permission level.
    ///
    /// The agent kept whatever native mode the old session had, which may be
    /// wider than the outside grant that caused this turn. rein refuses instead
    /// of running it at an unknown level.
    #[tokio::test(flavor = "current_thread")]
    async fn a_resumed_session_without_modes_is_refused_below_full_access() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": initialize["id"],
                    "result": {
                        "protocolVersion": 1,
                        "agentCapabilities": {"loadSession": true}
                    }
                }),
            )
            .await;
            let load = next_frame(&mut reader).await;
            assert_eq!(load["method"], "session/load");
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": load["id"],
                    "result": {"sessionId": "s-old"}
                }),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.resume_id = Some("s-old".into());
        let error = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .err()
            .expect("an unconfirmed resumed mode is refused");
        agent.await.expect("agent");
        match error {
            // The daemon turns this typed refusal into a fresh session for the
            // same turn rather than failing it.
            HarnessError::ResumeUnconfirmed { mode, .. } => {
                assert_eq!(mode, "default", "the refusal names the requested mode")
            }
            other => panic!("expected ResumeUnconfirmed, got {other:?}"),
        }
    }

    /// Starts a resume against an agent that answers its load (or resume)
    /// request with `reply`, or closes the transport when `reply` is `None`.
    async fn start_resume_answered(
        capabilities: Value,
        method: &'static str,
        reply: Option<Value>,
    ) -> HarnessError {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());
        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": initialize["id"],
                    "result": {"protocolVersion": 1, "agentCapabilities": capabilities}
                }),
            )
            .await;
            let request = next_frame(&mut reader).await;
            assert_eq!(request["method"], method);
            match reply {
                Some(error) => {
                    send_frame(
                        &mut writer,
                        json!({"jsonrpc": "2.0", "id": request["id"], "error": error}),
                    )
                    .await;
                }
                // The agent died before it answered.
                None => drop(writer),
            }
        });
        let mut spec = acp_spec(workspace.path());
        spec.resume_id = Some("s-gone".into());
        let error = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .err()
            .expect("the resume fails");
        agent.await.expect("agent");
        error
    }

    /// An agent that refuses `session/load` with an RPC error no longer has
    /// the conversation: the daemon continues on a fresh session (ADR-200).
    #[tokio::test(flavor = "current_thread")]
    async fn a_refused_session_load_means_the_conversation_is_gone() {
        let error = start_resume_answered(
            json!({"loadSession": true}),
            "session/load",
            Some(json!({"code": -32603, "message": "Session not found: s-gone"})),
        )
        .await;
        match error {
            HarnessError::ResumeGone { message, .. } => {
                assert!(message.contains("Session not found"), "{message}")
            }
            other => panic!("expected ResumeGone, got {other:?}"),
        }
    }

    /// The same holds for an agent that only advertises `session/resume`.
    #[tokio::test(flavor = "current_thread")]
    async fn a_refused_session_resume_means_the_conversation_is_gone() {
        let error = start_resume_answered(
            json!({"sessionCapabilities": {"resume": {}}}),
            "session/resume",
            Some(json!({"code": -32602, "message": "unknown session"})),
        )
        .await;
        assert!(
            matches!(error, HarnessError::ResumeGone { .. }),
            "expected ResumeGone, got {error:?}"
        );
    }

    /// Sign-in, a busy SDK and a dropped connection all keep the stored session.
    #[tokio::test(flavor = "current_thread")]
    async fn a_resume_that_fails_for_other_reasons_keeps_the_conversation() {
        let auth = start_resume_answered(
            json!({"loadSession": true}),
            "session/load",
            Some(json!({"code": -32000, "message": "Authentication required"})),
        )
        .await;
        assert!(
            matches!(auth, HarnessError::AuthenticationRequired { .. }),
            "sign-in refusal: {auth:?}"
        );
        let busy = start_resume_answered(
            json!({"sessionCapabilities": {"resume": {}}}),
            "session/resume",
            Some(json!({"code": -32603, "message": "Open elsewhere",
                        "data": {"reinKeepConversation": true}})),
        )
        .await;
        assert!(
            matches!(&busy, HarnessError::Protocol { message, .. } if message.contains("Open elsewhere")),
            "temporary SDK refusal: {busy:?}"
        );
        let closed =
            start_resume_answered(json!({"loadSession": true}), "session/load", None).await;
        assert!(
            matches!(closed, HarnessError::Transport { .. }),
            "dead transport: {closed:?}"
        );
    }

    /// Full access is the one mode no native mode can exceed, so a resumed
    /// session with no catalogue may still serve a full-access thread.
    #[tokio::test(flavor = "current_thread")]
    async fn a_resumed_session_without_modes_is_allowed_at_full_access() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": initialize["id"],
                    "result": {
                        "protocolVersion": 1,
                        "agentCapabilities": {"loadSession": true}
                    }
                }),
            )
            .await;
            let load = next_frame(&mut reader).await;
            assert_eq!(load["method"], "session/load");
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": load["id"],
                    "result": {"sessionId": "s-old"}
                }),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.resume_id = Some("s-old".into());
        spec.runtime_mode = RuntimeMode::FullAccess;
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("full access cannot be exceeded by the native mode")
            .into_session();
        let mut events = session.events();
        match events.next().await.expect("session started") {
            HarnessEvent::SessionStarted { session_id } => assert_eq!(session_id, "s-old"),
            other => panic!("unexpected first event {other:?}"),
        }
        drop(events);
        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_non_default_mode_is_refused_when_the_agent_advertised_no_modes() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.runtime_mode = RuntimeMode::FullAccess;
        let error = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .err()
            .expect("an empty catalogue cannot map a non-default mode");
        agent.await.expect("agent");
        match error {
            HarnessError::Unsupported { feature, .. } => {
                assert!(
                    feature.contains("auto") && feature.contains("no mode catalogue"),
                    "the refusal explains the missing catalogue: {feature}"
                );
            }
            other => panic!("expected Unsupported, got {other:?}"),
        }
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_default_mode_still_starts_without_a_mode_catalogue() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("approval required asks for no mode change")
        .into_session();
        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_default_model_alias_is_deferred_on_a_live_session() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
            )
            .await;
            let new_session = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": new_session["id"],
                    "result": {
                        "sessionId": "s-1",
                        "models": {
                            "availableModels": [
                                {"modelId": "m-1", "name": "M one"},
                                {"modelId": "m-2", "name": "M two"}
                            ],
                            "currentModelId": "m-1"
                        }
                    }
                }),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.model = "m-1".into();
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("start session")
            .into_session();
        agent.await.expect("agent");

        let error = session
            .set_model("default")
            .await
            .expect_err("a live session cannot reset to the agent's default");
        match error {
            HarnessError::Deferred { feature, .. } => assert!(
                feature.contains("default"),
                "the deferral names the value: {feature}"
            ),
            other => panic!("expected Deferred, got {other:?}"),
        }
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn the_effort_config_option_is_sent_at_start_and_in_place() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            let initialize = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": initialize["id"], "result": {"protocolVersion": 1}}),
            )
            .await;
            let new_session = next_frame(&mut reader).await;
            assert_eq!(new_session["method"], "session/new");
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "id": new_session["id"],
                    "result": {
                        "sessionId": "s-1",
                        "configOptions": [{
                            "id": "reasoning_effort",
                            "name": "Reasoning effort",
                            "category": "thought_level",
                            "type": "select",
                            "currentValue": "low",
                            "options": [
                                {"value": "low", "name": "Low"},
                                {"value": "high", "name": "High"}
                            ]
                        }]
                    }
                }),
            )
            .await;

            let start = next_frame(&mut reader).await;
            assert_eq!(start["method"], "session/set_config_option");
            assert_eq!(start["params"]["sessionId"], "s-1");
            assert_eq!(start["params"]["configId"], "reasoning_effort");
            assert_eq!(start["params"]["value"], "high");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": start["id"], "result": {}}),
            )
            .await;

            let switch = next_frame(&mut reader).await;
            assert_eq!(switch["method"], "session/set_config_option");
            assert_eq!(switch["params"]["configId"], "reasoning_effort");
            assert_eq!(switch["params"]["value"], "low");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": switch["id"], "result": {}}),
            )
            .await;
        });

        let mut spec = acp_spec(workspace.path());
        spec.reasoning_effort = Some("high".into());
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("start session")
            .into_session();
        session
            .set_reasoning_effort(Some("low"))
            .await
            .expect("switch effort in place");
        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn a_deliberate_teardown_does_not_publish_a_second_exit_error() {
        let (tx, rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let bridge = spawn_event_bridge(
            idle_client(),
            rx,
            out_tx,
            Arc::new(Mutex::new(AcpShared::new())),
            Arc::new(AtomicBool::new(false)),
            policy(),
            None,
        );

        // The client killed the agent itself after a write deadline; the failure
        // that caused it is already on the stream.
        tx.send(AcpEvent::Exited {
            status: "exited: 9".into(),
            stderr: String::new(),
            deliberate: true,
        })
        .await
        .expect("send");
        tx.send(AcpEvent::Error {
            message: "the prompt timed out".into(),
            retryable: false,
        })
        .await
        .expect("send");
        match out_rx.recv().await.expect("event") {
            HarnessEvent::Error { message, .. } => {
                assert_eq!(message, "the prompt timed out");
            }
            other => panic!("unexpected event {other:?}"),
        }

        // A crash the client did not cause still reports the exit.
        tx.send(AcpEvent::Exited {
            status: "exited: 1".into(),
            stderr: "boom".into(),
            deliberate: false,
        })
        .await
        .expect("send");
        match out_rx.recv().await.expect("event") {
            HarnessEvent::TransportClosed { message, .. } => {
                assert!(
                    message.contains("test-agent exited (exited: 1)"),
                    "unexpected exit error: {message}"
                );
            }
            other => panic!("unexpected event {other:?}"),
        }
        bridge.abort();
    }

    #[tokio::test]
    async fn an_exit_report_with_a_reset_still_reports_the_death() {
        fn limit(text: &str, _: DateTime<Utc>) -> Option<LimitSignal> {
            text.contains("rate limit").then(|| LimitSignal {
                reset_at: Some(Utc::now()),
                message: text.to_string(),
            })
        }
        let policy = AcpSessionPolicy {
            detect_limit: limit,
            ..policy()
        };
        let (tx, rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let bridge = spawn_event_bridge(
            idle_client(),
            rx,
            out_tx,
            Arc::new(Mutex::new(AcpShared::new())),
            Arc::new(AtomicBool::new(false)),
            policy,
            None,
        );

        tx.send(AcpEvent::Exited {
            status: "exited: 7".into(),
            stderr: "rate limit reached".into(),
            deliberate: false,
        })
        .await
        .expect("send");

        assert!(
            matches!(
                out_rx.recv().await.expect("limit"),
                HarnessEvent::LimitHit {
                    reset_at: Some(_),
                    auto_resume: true,
                }
            ),
            "the exit report's reset reaches the schedule"
        );
        match out_rx.recv().await.expect("exit") {
            HarnessEvent::TransportClosed { kind, reset_at, .. } => {
                assert_eq!(kind, TransportCloseKind::Exit);
                assert!(
                    reset_at.is_some(),
                    "the exit report carries the reset, so a consumer that kept it has it"
                );
            }
            other => panic!("the exit report is still the death: {other:?}"),
        }
        bridge.abort();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_stop_after_end_turn_does_not_interrupt_the_next_turn() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            for _ in 0..2 {
                let prompt = next_frame(&mut reader).await;
                assert_eq!(prompt["method"], "session/prompt");
                send_frame(
                    &mut writer,
                    json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "end_turn"}}),
                )
                .await;
            }
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: "first".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);

        // The agent ended its turn; the daemon has not consumed the completion
        // yet, so a Stop still arrives while the thread looks busy.
        session.interrupt().await.expect("stop");

        session
            .send(UserInput {
                text: "second".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        assert_eq!(
            next_turn_status(&mut events).await,
            TurnStatus::Completed,
            "a late Stop must not mark the next turn interrupted"
        );

        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_missing_stop_reason_fails_the_turn() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {}}),
            )
            .await;
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: "hello".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");

        let (status, errors) = tokio::time::timeout(Duration::from_secs(5), async {
            let mut errors = Vec::new();
            loop {
                match events.next().await.expect("event") {
                    HarnessEvent::Error { message, .. } => errors.push(message),
                    HarnessEvent::TurnCompleted { status, .. } => return (status, errors),
                    _ => {}
                }
            }
        })
        .await
        .expect("timed out waiting for the turn");
        assert_eq!(status, TurnStatus::Failed);
        assert!(
            errors
                .iter()
                .any(|message| message == "the agent ended the turn without a stop reason"),
            "the failure names the missing stop reason: {errors:?}"
        );
        assert_eq!(
            session.last_turn().expect("a turn report").stop_reason,
            None
        );

        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    /// A turn's last update reaches its turn, not the one after it.
    ///
    /// The prompt task publishes the turn's settlement and the bridge forwards
    /// the turn's updates on the same channel, from two tasks. Without the
    /// reader's order the settlement could overtake an update the reader had
    /// already taken, and the text the agent wrote before its reply would land
    /// after the completion.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_turns_last_update_is_never_delivered_after_its_completion() {
        for run in 0..100 {
            let workspace = tempfile::tempdir().expect("tempdir");
            let (client, mut reader, mut writer) = acp_pair(workspace.path());
            let agent = tokio::spawn(async move {
                handshake(&mut reader, &mut writer).await;
                let prompt = next_frame(&mut reader).await;
                assert_eq!(prompt["method"], "session/prompt");
                // The last words arrive, then the reply: exactly the order a
                // real peer writes them in.
                send_frame(
                    &mut writer,
                    json!({
                        "jsonrpc": "2.0",
                        "method": "session/update",
                        "params": {
                            "sessionId": "s-1",
                            "update": {
                                "sessionUpdate": "agent_message_chunk",
                                "content": {"type": "text", "text": "last words"}
                            }
                        }
                    }),
                )
                .await;
                send_frame(
                    &mut writer,
                    json!({
                        "jsonrpc": "2.0",
                        "id": prompt["id"],
                        "result": {"stopReason": "end_turn"}
                    }),
                )
                .await;
            });

            let mut session = AcpSession::start(
                &client,
                &acp_spec(workspace.path()),
                policy(),
                workspace.path(),
            )
            .await
            .expect("start session")
            .into_session();
            let mut events = session.events();
            session
                .send(UserInput {
                    text: "hello".into(),
                    attachments: Vec::new(),
                })
                .await
                .expect("send");

            let mut text = String::new();
            let mut completed = false;
            while let Some(event) = events.next().await {
                match event {
                    HarnessEvent::TextDelta { text: delta } => {
                        assert!(
                            !completed,
                            "run {run}: the turn's text arrived after its completion"
                        );
                        text.push_str(&delta);
                    }
                    HarnessEvent::TurnCompleted { status, .. } => {
                        assert_eq!(status, TurnStatus::Completed, "run {run}");
                        completed = true;
                        break;
                    }
                    _ => {}
                }
            }
            assert!(completed, "run {run}: the turn never completed");
            assert_eq!(text, "last words", "run {run}");

            agent.await.expect("agent");
            session.shutdown().await.expect("shutdown");
        }
    }

    /// An update that arrives after its turn settled has no turn to land on.
    ///
    /// The bridge forwards a turn's updates and its settlement on one channel.
    /// Once the settlement is delivered, a `session/update` still coming from
    /// the agent belongs to the turn that already ended; applying it would put
    /// the finished turn's words on the next one.
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_update_after_a_turns_settlement_is_not_applied_to_the_next_turn() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());
        let (settled_tx, settled_rx) = tokio::sync::oneshot::channel::<()>();
        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "s-1",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "first turn"}
                        }
                    }
                }),
            )
            .await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "end_turn"}}),
            )
            .await;
            // The consumer has now read the settlement: everything the agent
            // writes from here belongs to no turn.
            let _ = settled_rx.await;
            send_frame(
                &mut writer,
                json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {
                        "sessionId": "s-1",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "late words"}
                        }
                    }
                }),
            )
            .await;
            // Answer the second prompt with no text of its own.
            let second = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": second["id"], "result": {"stopReason": "end_turn"}}),
            )
            .await;
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: "first".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");

        let mut first_text = String::new();
        let mut settled = false;
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while let Ok(Some(event)) = tokio::time::timeout_at(deadline, events.next()).await {
            match event {
                HarnessEvent::TextDelta { text } => first_text.push_str(&text),
                HarnessEvent::TurnCompleted { status, .. } => {
                    assert_eq!(status, TurnStatus::Completed);
                    settled = true;
                    break;
                }
                _ => {}
            }
        }
        assert!(settled, "the first turn settled");
        assert_eq!(first_text, "first turn");

        // Everything the agent writes now is dropped before it reaches the
        // stream: wait for a moment that would deliver it if it were kept.
        let _ = settled_tx.send(());
        let quiet = tokio::time::timeout(Duration::from_millis(200), async {
            while let Some(event) = events.next().await {
                if let HarnessEvent::TextDelta { text } = event {
                    return Some(text);
                }
            }
            None
        })
        .await;
        assert!(
            !matches!(quiet, Ok(Some(_))),
            "the finished turn's late update was delivered: {quiet:?}"
        );

        // The next turn starts clean.
        session
            .send(UserInput {
                text: "second".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        let mut second_text = String::new();
        let deadline = tokio::time::Instant::now() + Duration::from_secs(5);
        while let Ok(Some(event)) = tokio::time::timeout_at(deadline, events.next()).await {
            match event {
                HarnessEvent::TextDelta { text } => second_text.push_str(&text),
                HarnessEvent::TurnCompleted { status, .. } => {
                    assert_eq!(status, TurnStatus::Completed);
                    break;
                }
                _ => {}
            }
        }
        assert_eq!(second_text, "", "the next turn has no text of its own");

        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    /// An update tagged with a settled prompt never reaches the turn that
    /// replaced it, even when it is read after the next prompt started.
    ///
    /// ACP carries no turn id on `session/update`, so the bridge tags every
    /// update with the prompt generation the reader saw when it read the frame.
    /// An update whose tag is not the running prompt's belongs to the turn that
    /// already ended: applying it would put the finished turn's words on the new
    /// prompt (and keep a promoted turn from going back to the queue).
    #[tokio::test]
    async fn an_update_from_a_settled_prompt_is_dropped_after_the_next_prompt_starts() {
        let (tx, rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let bridge = spawn_event_bridge(
            idle_client(),
            rx,
            out_tx,
            Arc::new(Mutex::new(AcpShared::new())),
            Arc::new(AtomicBool::new(false)),
            policy(),
            None,
        );
        let update = |text: &str, generation: u64| AcpEvent::SessionUpdate {
            generation,
            session_id: "s-1".into(),
            update: parse_session_update(&json!({
                "sessionId": "s-1",
                "update": {
                    "sessionUpdate": "agent_message_chunk",
                    "content": {"type": "text", "text": text}
                }
            }))
            .expect("update")
            .1,
            meta: Value::Null,
        };

        // Turn 1's update and settlement, then turn 2 starts.
        tx.send(AcpEvent::PromptStarted { generation: 1 })
            .await
            .expect("send");
        tx.send(update("first turn", 1)).await.expect("send");
        tx.send(AcpEvent::Settled {
            generation: 1,
            events: vec![HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                usage: Usage::default(),
            }],
        })
        .await
        .expect("send");
        tx.send(AcpEvent::PromptStarted { generation: 2 })
            .await
            .expect("send");
        // A stale frame read after turn 2 started still carries turn 1's tag.
        tx.send(update("late words", 1)).await.expect("send");
        tx.send(update("second turn", 2)).await.expect("send");
        tx.send(AcpEvent::Settled {
            generation: 2,
            events: vec![HarnessEvent::TurnCompleted {
                status: TurnStatus::Completed,
                usage: Usage::default(),
            }],
        })
        .await
        .expect("send");

        let mut text = Vec::new();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = out_rx.recv().await {
                match event {
                    HarnessEvent::TextDelta { text: delta } => text.push(delta),
                    HarnessEvent::TurnCompleted { .. } => {}
                    other => panic!("unexpected event {other:?}"),
                }
                if text.len() == 2 {
                    break;
                }
            }
        })
        .await
        .expect("the bridge published both turns");
        assert_eq!(
            text,
            vec!["first turn".to_string(), "second turn".to_string()],
            "the settled prompt's late update was applied to the next turn"
        );
        bridge.abort();
    }

    #[tokio::test]
    async fn an_acp_context_overflow_in_error_data_reaches_the_daemon() {
        let workspace = tempfile::tempdir().unwrap();
        let (client, mut reader, mut writer) = acp_pair(workspace.path());
        let agent =
            tokio::spawn(async move {
                handshake(&mut reader, &mut writer).await;
                let prompt = next_frame(&mut reader).await;
                send_frame(&mut writer, json!({"jsonrpc":"2.0","id":prompt["id"],"error":{
                "code":-32603, "message":"Bad request","data":{"code":"context_length_exceeded"}
            }})).await;
                writer
            });
        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .unwrap()
        .into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: "hi".into(),
                attachments: Vec::new(),
            })
            .await
            .unwrap();
        let _writer = agent.await.unwrap();
        tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = events.next().await {
                if let HarnessEvent::Error { message, .. } = event {
                    assert!(crate::is_context_overflow(&message), "{message}");
                    return;
                }
            }
            panic!("missing ACP refusal");
        })
        .await
        .unwrap();
        session.shutdown().await.unwrap();
    }

    #[tokio::test(flavor = "current_thread")]
    async fn a_token_limited_turn_is_not_reported_as_completed() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut reader, mut writer) = acp_pair(workspace.path());

        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let prompt = next_frame(&mut reader).await;
            assert_eq!(prompt["method"], "session/prompt");
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": prompt["id"], "result": {"stopReason": "max_tokens"}}),
            )
            .await;
        });

        let mut session = AcpSession::start(
            &client,
            &acp_spec(workspace.path()),
            policy(),
            workspace.path(),
        )
        .await
        .expect("start session")
        .into_session();
        let mut events = session.events();
        session
            .send(UserInput {
                text: "hello".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");

        let status = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = events.next().await {
                if let HarnessEvent::TurnCompleted { status, .. } = event {
                    return status;
                }
            }
            panic!("the event stream ended before the turn completed");
        })
        .await
        .expect("timed out waiting for the turn");
        assert_eq!(status, TurnStatus::TokenLimit);
        assert_eq!(
            session
                .last_turn()
                .expect("a turn report")
                .stop_reason
                .as_deref(),
            Some("max_tokens")
        );

        agent.await.expect("agent");
        session.shutdown().await.expect("shutdown");
    }

    fn attachment(path: &Path, media_type: &str) -> AttachmentRef {
        AttachmentRef {
            id: "blob-1".to_string().into(),
            path: path.to_path_buf(),
            media_type: media_type.to_string(),
        }
    }

    /// A Stop while the images are still decoded has no prompt at the agent
    /// to cancel: the prompt is never written, and the session's own start
    /// attachments go with the next one.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_stop_while_attachments_are_prepared_writes_no_prompt() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let slow = workspace.path().join("photo.png");
        crate::test_scripts::hold_reader(&slow);
        let (client, mut reader, mut writer) = acp_pair(workspace.path());
        let agent = tokio::spawn(async move {
            handshake(&mut reader, &mut writer).await;
            let frame = next_frame(&mut reader).await;
            send_frame(
                &mut writer,
                json!({"jsonrpc": "2.0", "id": frame["id"], "result": {"stopReason": "end_turn"}}),
            )
            .await;
            frame
        });
        let mut spec = acp_spec(workspace.path());
        spec.attachments = vec![attachment(&slow, "image/png")];
        let mut session = AcpSession::start(&client, &spec, policy(), workspace.path())
            .await
            .expect("start session")
            .session;
        session.capabilities.image = true;
        let mut events = session.events();
        let stop = session.interrupt_handle().expect("a handle");
        let input = |text: &str| UserInput {
            text: text.into(),
            attachments: Vec::new(),
        };

        let mut send = session.send(input("first"));
        assert!(futures::poll!(send.as_mut()).is_pending());
        stop.interrupt().await.expect("stop");
        let release = crate::test_scripts::let_go(&slow);
        let error = send.await.expect_err("stopped before the write");
        assert!(matches!(error, HarnessError::NotSent { .. }), "{error:?}");
        release.join().expect("release");
        assert_ne!(session.agent_state(), AgentState::Thinking);

        std::fs::remove_file(&slow).expect("remove the pipe");
        image::GrayImage::new(1, 1).save(&slow).expect("write");
        session.send(input("second")).await.expect("send");
        assert_eq!(next_turn_status(&mut events).await, TurnStatus::Completed);
        let first_frame = agent.await.expect("agent");
        assert_eq!(first_frame["method"], "session/prompt", "{first_frame}");
        let prompt = first_frame["params"]["prompt"].to_string();
        assert!(
            prompt.contains("second") && !prompt.contains("first"),
            "{prompt}"
        );
        assert!(prompt.contains("\"image\""), "{prompt}");
        session.shutdown().await.expect("shutdown");
    }

    #[test]
    fn images_are_inlined_only_when_capable() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let path = workspace.path().join("pixel.png");
        image::GrayImage::new(1, 1).save(&path).expect("write");
        let content = build_prompt(
            "",
            &[attachment(&path, "image/png")],
            &AgentCapabilities::default(),
            HarnessKind::Acp,
        )
        .expect("prompt");
        assert!(matches!(
            &content[0],
            PromptContent::Text(text) if text.contains("saved at")
        ));

        let content = build_prompt(
            "",
            &[attachment(&path, "image/png")],
            &AgentCapabilities {
                image: true,
                ..AgentCapabilities::default()
            },
            HarnessKind::Acp,
        )
        .expect("prompt");
        assert!(matches!(&content[0], PromptContent::Image { .. }));

        // A format the model may not read, and bytes that are no image, are
        // named instead of inlined.
        let heic = workspace.path().join("photo.heic");
        std::fs::write(&heic, b"ftypheic").expect("write");
        let broken = workspace.path().join("broken.png");
        std::fs::write(&broken, [0x89, b'P', b'N', b'G']).expect("write");
        let content = build_prompt(
            "",
            &[
                attachment(&heic, "image/heif"),
                attachment(&broken, "image/png"),
            ],
            &AgentCapabilities {
                image: true,
                ..AgentCapabilities::default()
            },
            HarnessKind::Acp,
        )
        .expect("prompt");
        assert!(matches!(
            content.as_slice(),
            [PromptContent::Text(text)] if text.contains("photo.heic") && text.contains("broken.png")
        ));
    }

    #[test]
    fn usage_includes_cached_input() {
        let usage = AcpUsage {
            input_tokens: 10,
            output_tokens: 2,
            cached_read_tokens: 3,
            cached_write_tokens: 4,
            thought_tokens: 1,
            total_tokens: 19,
        };
        let mapped = usage_from_acp(&usage, 1200);
        assert_eq!(mapped.input_tokens, 17);
        assert_eq!(mapped.output_tokens, 2);
        assert_eq!(mapped.cached_input_tokens, 3);
        assert_eq!(mapped.duration_ms, 1200);
    }

    #[test]
    fn a_custom_command_title_keeps_its_execute_kind_on_completion() {
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        let start = AcpToolCall::from_value(
            &json!({"toolCallId":"c","kind":"execute","title":"run it","status":"in_progress"}),
        );
        tool_event(&start, &shared);
        let update = AcpToolCall::from_value(
            &json!({"toolCallId":"c","status":"completed","rawOutput":"tests passed"}),
        );
        let HarnessEvent::ToolCall { tool_call } = tool_event(&update, &shared) else {
            panic!("missing command")
        };
        assert_eq!(tool_call.name, "run it");
        assert_eq!(serde_json::to_value(tool_call).unwrap()["is_command"], true);
    }

    #[test]
    fn a_status_only_completion_keeps_the_tool_input() {
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        let started = AcpToolCall::from_value(&json!({
            "toolCallId": "call-3",
            "name": "read_file",
            "kind": "read",
            "status": "in_progress",
            "title": "Read package.json",
            "rawInput": {"path": "/w/package.json"},
            "locations": [{"path": "/w/package.json"}]
        }));
        let HarnessEvent::ToolCall { tool_call } = tool_event(&started, &shared) else {
            panic!("expected a tool call");
        };
        assert_eq!(tool_call.input, Some(json!({"path": "/w/package.json"})));

        let update = AcpToolCall::from_value(&json!({
            "toolCallId": "call-3",
            "status": "completed"
        }));
        let HarnessEvent::ToolCall { tool_call } = tool_event(&update, &shared) else {
            panic!("expected a tool call");
        };
        assert_eq!(
            tool_call.input,
            Some(json!({"path": "/w/package.json"})),
            "a status-only update must not drop the input the row expands into"
        );
    }

    #[test]
    fn a_status_only_completion_keeps_the_output_and_stats() {
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        let push = |update: Value| match tool_event(&AcpToolCall::from_value(&update), &shared) {
            HarnessEvent::ToolCall { tool_call } => tool_call,
            other => panic!("expected a tool call, got {other:?}"),
        };
        push(json!({
            "toolCallId": "run",
            "kind": "execute",
            "status": "in_progress",
            "content": [{"type": "content", "content": {"type": "text", "text": "built"}}]
        }));
        let done = push(json!({"toolCallId": "run", "status": "completed", "content": []}));
        assert_eq!(done.output.as_deref(), Some("built"));

        // The exit code arrives apart from the text and does not replace it.
        push(json!({
            "toolCallId": "exit",
            "kind": "execute",
            "status": "in_progress",
            "content": [{"type": "content", "content": {"type": "text", "text": "built"}}]
        }));
        let done = push(json!({
            "toolCallId": "exit",
            "status": "completed",
            "rawOutput": {"exitCode": 0}
        }));
        assert_eq!(done.output.as_deref(), Some("built"));

        let edited = push(json!({
            "toolCallId": "edit",
            "kind": "edit",
            "status": "in_progress",
            "content": [{"type": "diff", "path": "/w/a", "oldText": "a", "newText": "b\nc"}]
        }));
        assert!(edited.stats.is_some());
        let done = push(json!({"toolCallId": "edit", "status": "completed"}));
        assert_eq!(done.stats, edited.stats);
        assert_eq!(done.output, edited.output);

        push(json!({
            "toolCallId": "find",
            "kind": "search",
            "status": "in_progress",
            "rawOutput": "Found 3 files"
        }));
        let done = push(json!({"toolCallId": "find", "status": "completed"}));
        assert_eq!(
            done.stats,
            Some(rein_protocol::ToolStats::Matches {
                count: 3,
                unit: rein_protocol::MatchUnit::Files
            })
        );
        assert!(lock(&shared).tool_labels.is_empty());
    }

    #[test]
    fn a_title_only_call_takes_a_later_title_as_its_name() {
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        let started = AcpToolCall::from_value(&json!({
            "toolCallId": "call-4",
            "status": "in_progress",
            "title": "Read package.json"
        }));
        let HarnessEvent::ToolCall { tool_call } = tool_event(&started, &shared) else {
            panic!("expected a tool call");
        };
        assert_eq!(tool_call.name, "Read package.json");

        let update = AcpToolCall::from_value(&json!({
            "toolCallId": "call-4",
            "status": "in_progress",
            "title": "Read apps/ui/package.json"
        }));
        let HarnessEvent::ToolCall { tool_call } = tool_event(&update, &shared) else {
            panic!("expected a tool call");
        };
        assert_eq!(
            tool_call.name, "Read apps/ui/package.json",
            "a title-only call has no other name, so the newer title becomes it"
        );
    }

    #[test]
    fn a_status_only_update_keeps_a_kind_only_tools_name() {
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        let started = AcpToolCall::from_value(&json!({
            "toolCallId": "call-2",
            "kind": "read",
            "status": "in_progress"
        }));
        let HarnessEvent::ToolCall { tool_call } = tool_event(&started, &shared) else {
            panic!("expected a tool call");
        };
        assert_eq!(tool_call.name, "Read");

        let update = AcpToolCall::from_value(&json!({
            "toolCallId": "call-2",
            "status": "completed"
        }));
        let HarnessEvent::ToolCall { tool_call } = tool_event(&update, &shared) else {
            panic!("expected a tool call");
        };
        assert_eq!(
            tool_call.name, "Read",
            "a status-only update must not rename the call to other"
        );
        assert_eq!(tool_call.summary, "");
    }

    #[test]
    fn a_later_title_updates_the_summary_but_keeps_the_tool_name() {
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        let started = AcpToolCall::from_value(&json!({
            "toolCallId": "call-1",
            "name": "read_file",
            "kind": "read",
            "status": "in_progress",
            "title": "Read package.json",
            "locations": [{"path": "/w/package.json"}]
        }));
        let HarnessEvent::ToolCall { tool_call } = tool_event(&started, &shared) else {
            panic!("expected a tool call");
        };
        assert_eq!(tool_call.name, "read_file");

        let update = AcpToolCall::from_value(&json!({
            "toolCallId": "call-1",
            "status": "in_progress",
            "title": "Read apps/ui/package.json"
        }));
        let HarnessEvent::ToolCall { tool_call } = tool_event(&update, &shared) else {
            panic!("expected a tool call");
        };
        assert_eq!(
            tool_call.name, "read_file",
            "the title is not the tool name"
        );
        assert_eq!(tool_call.summary, "Read apps/ui/package.json");
    }

    #[tokio::test]
    async fn a_failed_stdout_read_is_not_reported_as_an_eof() {
        let (tx, rx) = mpsc::channel(8);
        let (out_tx, mut out_rx) = mpsc::channel(8);
        let bridge = spawn_event_bridge(
            idle_client(),
            rx,
            out_tx,
            Arc::new(Mutex::new(AcpShared::new())),
            Arc::new(AtomicBool::new(false)),
            policy(),
            None,
        );

        tx.send(AcpEvent::Closed {
            message: "the ACP agent stdout closed".into(),
            kind: TransportCloseKind::Read,
        })
        .await
        .expect("send");

        match out_rx.recv().await.expect("event") {
            HarnessEvent::TransportClosed { kind, .. } => assert_eq!(
                kind,
                TransportCloseKind::Read,
                "the bridge keeps the read error the reader observed"
            ),
            other => panic!("unexpected event {other:?}"),
        }
        bridge.abort();
    }

    #[test]
    fn titleless_tool_updates_keep_the_earlier_name_and_summary() {
        let shared = Arc::new(Mutex::new(AcpShared::new()));
        let started = AcpToolCall::from_value(&json!({
            "toolCallId": "call-1",
            "name": "read_file",
            "kind": "read",
            "status": "in_progress",
            "title": "Read package.json",
            "locations": [{"path": "/w/package.json"}]
        }));
        let HarnessEvent::ToolCall { tool_call } = tool_event(&started, &shared) else {
            panic!("expected a tool call");
        };
        assert_eq!(tool_call.name, "read_file");
        assert_eq!(tool_call.summary, "Read package.json");

        let update = AcpToolCall::from_value(&json!({
            "toolCallId": "call-1",
            "kind": "read",
            "status": "completed",
            "rawOutput": "{\"name\":\"rein\"}"
        }));
        let HarnessEvent::ToolCall { tool_call } = tool_event(&update, &shared) else {
            panic!("expected a tool call");
        };
        assert_eq!(tool_call.name, "read_file");
        assert_eq!(tool_call.summary, "Read package.json");
        assert!(tool_call.output.is_some());
        assert!(lock(&shared).tool_labels.is_empty(), "the id is forgotten");
    }

    #[test]
    fn advertised_modes_map_to_rein_permissions() {
        assert_eq!(
            runtime_mode_for_id("default"),
            Some(RuntimeMode::ApprovalRequired)
        );
        assert_eq!(
            runtime_mode_for_id("accept-edits"),
            Some(RuntimeMode::AutoAcceptEdits)
        );
        assert_eq!(runtime_mode_for_id("plan"), Some(RuntimeMode::Plan));
        assert_eq!(runtime_mode_for_id("auto"), Some(RuntimeMode::FullAccess));
        assert_eq!(runtime_mode_for_id("agent-specific-mode"), None);

        let modes = vec![crate::acp::AcpMode {
            id: "plan".into(),
            name: "Plan".into(),
            description: None,
        }];
        assert_eq!(
            AcpPermissions::Advertised
                .mode_id(RuntimeMode::Plan, &modes)
                .as_deref(),
            Some("plan")
        );
        assert_eq!(
            AcpPermissions::Advertised.mode_id(RuntimeMode::FullAccess, &modes),
            None
        );
    }
}
