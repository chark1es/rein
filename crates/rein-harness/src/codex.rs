//! The Codex adapter (ADR-005).
//!
//! # Transport
//!
//! One long-lived `codex app-server` process per session, spoken to over
//! newline-delimited JSON-RPC on stdio:
//!
//! ```text
//! codex app-server -c thread_unload_delay_secs=0 [provider overrides]
//! ```
//!
//! The adapter performs the `initialize` handshake, then `thread/start` (or
//! `thread/resume` with [`SessionSpec::resume_id`]) carrying the workspace,
//! model, approval policy, sandbox mode and the per-thread `mcp_servers.rein`
//! configuration. Turns are `turn/start` requests; Codex streams notifications
//! until `turn/completed`. The process stays alive between turns, so the only
//! time `thread/resume` runs is after the daemon restarts.
//!
//! # MCP injection
//!
//! Codex reads MCP servers from the thread's `config`, not from a file, so the
//! hub endpoint and bearer token ride the `thread/start` request and never
//! appear in argv or the child's environment (ADR-006).
//!
//! # Approvals
//!
//! Codex asks for permission with server-initiated JSON-RPC requests. The
//! stdout task decodes `item/commandExecution/requestApproval`,
//! `item/fileChange/requestApproval`, `item/permissions/requestApproval`,
//! `item/tool/requestUserInput` and the legacy `execCommandApproval` /
//! `applyPatchApproval` methods into [`HarnessEvent::ApprovalRequested`].
//! [`HarnessSession::respond_approval`] sends the matching JSON-RPC response.
//!
//! # Interrupt and shutdown
//!
//! Interrupt writes a turn-scoped `turn/interrupt` request. Shutdown closes
//! stdin, sends `SIGTERM` to the process group, waits five seconds, then
//! `SIGKILL`s the group (ADR-021).
//!
//! # Capacity retries
//!
//! A turn Codex fails with `serverOverloaded` is retried on the same thread
//! with empty input, up to five times with a 2–30 s backoff, inside the
//! person's one turn (ADR-212, see `capacity`).

use std::collections::{BTreeMap, HashMap, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};

use async_trait::async_trait;
use futures::stream::{BoxStream, StreamExt};
use rein_protocol::{
    AgentState, ApprovalDecision, HarnessKind, RewindMethod, RuntimeMode, SessionRewind, TurnStatus,
};
use serde_json::{Value, json};
use tokio::io::AsyncWriteExt;
use tokio::sync::{mpsc, oneshot};
use tokio_stream::wrappers::ReceiverStream;

use crate::attachments::{self, AttachmentClass, AttachmentDelivery};
use crate::claude_code::process::{GroupSignal, signal_group};
use crate::managed_program::{HarnessProgram, ManagedProgram};
use crate::{
    AttachmentRef, Harness, HarnessError, HarnessEvent, HarnessInstall, HarnessSession,
    InstructionsVia, SessionSpec, TransportCloseKind, TransportHealth, TurnReport, UserInput,
};

mod capacity;
mod instructions;
mod limit;
mod protocol;
mod subagents;
mod transport;

use instructions::{CodexChannel, compaction_notice};
use transport::Transport;

pub(crate) use limit::parse_reset_time as parse_codex_reset;

pub(crate) use protocol::image_generation_outcome;
pub use protocol::{ApprovalRequest, CodexParser, approval_from_request, approval_response};

/// Environment key for the MCP hub bearer token.
///
/// The same key is accepted by the Claude Code adapter; it is consumed here and
/// removed from the child's environment.
pub const ENV_MCP_AUTH_TOKEN: &str = "REIN_MCP_AUTH_TOKEN";
/// Alias for [`ENV_MCP_AUTH_TOKEN`].
pub const ENV_MCP_BEARER_TOKEN: &str = "REIN_MCP_BEARER_TOKEN";
/// Selects a Codex `model_providers` entry (for CLIProxyAPI or a gateway).
pub const ENV_MODEL_PROVIDER: &str = "REIN_CODEX_MODEL_PROVIDER";
/// Overrides the provider base URL (also accepts `OPENAI_BASE_URL`).
pub const ENV_BASE_URL: &str = "REIN_CODEX_BASE_URL";
/// Names the environment variable that holds the provider key.
///
/// The key itself rides the child environment under the named variable, never
/// argv; Codex resolves `model_providers.<id>.env_key` at request time.
pub const ENV_API_KEY_ENV: &str = "REIN_CODEX_API_KEY_ENV";
/// Overrides `wire_api` (only `responses` is accepted by Codex today).
pub const ENV_WIRE_API: &str = "REIN_CODEX_WIRE_API";

const MCP_TOOL_TIMEOUT_SECS: u64 = 3_900;
/// The service tier Codex labels "Fast" (2x speed, increased usage).
const FAST_SERVICE_TIER: &str = "priority";
const EVENT_CHANNEL_CAPACITY: usize = 512;
const STDIN_CHANNEL_CAPACITY: usize = 64;
const REQUEST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(120);
const SHUTDOWN_GRACE: std::time::Duration = std::time::Duration::from_secs(5);
const KILL_GRACE: std::time::Duration = std::time::Duration::from_secs(2);

/// Environment variables a nested Codex must not inherit.
pub(crate) const SCRUBBED_ENV: &[&str] = &["CODEX_THREAD_ID", "CODEX_SESSION_ID", "CODEX_CI"];

const REIN_ONLY_ENV: &[&str] = &[
    ENV_MCP_AUTH_TOKEN,
    ENV_MCP_BEARER_TOKEN,
    ENV_MODEL_PROVIDER,
    ENV_BASE_URL,
    ENV_API_KEY_ENV,
    ENV_WIRE_API,
    crate::extra_dirs::ENV_EXTRA_DIRS,
];

/// The Codex adapter.
#[derive(Clone, Debug, Default)]
pub struct CodexHarness {
    install: Option<HarnessInstall>,
    /// The program an administrator pinned; nothing else is started then.
    managed: Option<Arc<ManagedProgram>>,
    capacity: capacity::CapacityPolicy,
}

impl CodexHarness {
    /// Creates an adapter that discovers `codex` on this host.
    pub fn new() -> Self {
        Self::default()
    }

    /// Creates an adapter bound to a known installation.
    pub fn with_install(install: HarnessInstall) -> Self {
        Self {
            install: Some(install),
            ..Self::default()
        }
    }

    /// Creates an adapter that starts only the program an administrator
    /// pinned (docs/managed-deployments.md).
    pub fn with_managed_program(program: HarnessProgram) -> Self {
        Self {
            managed: Some(ManagedProgram::new(
                HarnessKind::Codex,
                program,
                version_from,
            )),
            ..Self::default()
        }
    }

    /// What starts `install`.
    fn program(&self, install: &HarnessInstall) -> HarnessProgram {
        crate::managed_program::program_for(self.managed.as_ref(), install)
    }

    /// The same adapter with another capacity retry policy, for the
    /// fake-app-server tests, which run on Unix only.
    #[cfg(all(test, unix))]
    fn with_capacity_policy(mut self, policy: capacity::CapacityPolicy) -> Self {
        self.capacity = policy;
        self
    }
}

#[async_trait]
impl Harness for CodexHarness {
    fn kind(&self) -> HarnessKind {
        HarnessKind::Codex
    }

    fn detect(&self) -> Option<HarnessInstall> {
        self.detect_install().install()
    }

    fn detect_install(&self) -> crate::Detection {
        match (&self.managed, &self.install) {
            (Some(managed), _) => managed.detect(),
            (None, Some(install)) => crate::Detection::Installed(install.clone()),
            (None, None) => detect_codex_install(),
        }
    }

    fn managed_program(&self) -> Option<&HarnessProgram> {
        self.managed.as_deref().map(ManagedProgram::program)
    }

    fn native_fork_scope(&self) -> Option<crate::NativeFork> {
        // `thread/fork` takes `lastTurnId`, so Codex copies the conversation
        // through the named turn and leaves later turns out.
        Some(crate::NativeFork::ThroughTurn)
    }

    fn rewind_method(&self) -> RewindMethod {
        RewindMethod::Native
    }

    async fn list_models(
        &self,
        install: &HarnessInstall,
    ) -> Result<Vec<rein_protocol::HarnessModel>, HarnessError> {
        crate::models::probe_codex(self.program(install), SCRUBBED_ENV).await
    }

    async fn list_commands(
        &self,
        _install: &HarnessInstall,
        workspace: Option<&std::path::Path>,
    ) -> Result<Vec<rein_protocol::HarnessCommand>, HarnessError> {
        let home = crate::commands::user_home().and_then(|home| {
            crate::homes::harness_home(HarnessKind::Codex, &home)
                .ok()
                .flatten()
        });
        let roots = crate::commands::codex_roots(home.as_deref(), workspace);
        let lists = tokio::task::spawn_blocking(move || {
            roots
                .iter()
                .map(|root| crate::commands::skills_in(root, '$'))
                .collect::<Vec<_>>()
        })
        .await
        .unwrap_or_default();
        Ok(crate::commands::merge(lists))
    }

    async fn read_account_limits(
        &self,
        install: &HarnessInstall,
    ) -> Result<rein_protocol::AccountLimit, HarnessError> {
        crate::account_limits::probe_codex_limits(self.program(install), SCRUBBED_ENV).await
    }

    async fn start_session(
        &self,
        spec: SessionSpec,
    ) -> Result<Box<dyn HarnessSession>, HarnessError> {
        if matches!(spec.rewind, Some(SessionRewind::ResumeAtMessage { .. })) {
            return Err(HarnessError::Unsupported {
                harness: self.kind(),
                feature: "that rewind boundary; Codex reverts to a provider turn".into(),
            });
        }
        let install = match &self.managed {
            Some(managed) => managed.detect_for_start().await?,
            None => {
                crate::versions::detect_for_start(
                    self.kind(),
                    self.install.clone(),
                    probe_codex_install,
                )
                .await?
            }
        };
        let program = self.program(&install);
        crate::agent_process::check_workspace(self.kind(), &spec.workspace).await?;

        let mut command = program.command();
        command
            .arg("app-server")
            .current_dir(&spec.workspace)
            .stdin(std::process::Stdio::piped())
            .stdout(std::process::Stdio::piped())
            .stderr(std::process::Stdio::piped());

        // T3 Code's own delay, disabled here so a thread unsubscribes at once.
        command.args(["-c", "thread_unload_delay_secs=0"]);
        for argument in provider_arguments(&spec.env_overrides) {
            command.args(["-c", &argument]);
        }
        if spec.foreign {
            let workspace = spec.workspace.clone();
            let arguments =
                crate::agent_process::prepare(self.kind(), move || untrusted_arguments(&workspace))
                    .await?;
            for argument in arguments {
                command.args(["-c", &argument]);
            }
        }

        for key in SCRUBBED_ENV {
            command.env_remove(key);
        }
        for (key, value) in &spec.env_overrides {
            if !REIN_ONLY_ENV.contains(&key.as_str()) {
                command.env(key, value);
            }
        }
        // Last: the administrator's value wins over the session's own.
        program.apply_env(&mut command);

        let mut child = crate::agent_process::on_worker(self.kind(), move || {
            crate::agent_process::spawn(command)
        })
        .await?
        .map_err(|error| HarnessError::Spawn {
            harness: self.kind(),
            message: format!("failed to spawn {}: {error}", install.path.display()),
        })?;
        let pid = child.id().ok_or_else(|| HarnessError::Spawn {
            harness: self.kind(),
            message: "codex exited before it reported a process id".into(),
        })?;

        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            signal_group(pid, GroupSignal::Kill);
            return Err(HarnessError::Spawn {
                harness: self.kind(),
                message: "codex was spawned without piped stdio".into(),
            });
        };

        let (events_tx, events_rx) = mpsc::channel(EVENT_CHANNEL_CAPACITY);
        let (stdin_tx, stdin_rx) = mpsc::channel(STDIN_CHANNEL_CAPACITY);
        let shared = Arc::new(Mutex::new(SharedState::new()));
        let delivery = events_tx.downgrade();
        let transport = Transport::hiding(program.hidden_values());
        let approvals = Arc::new(Mutex::new(HashMap::new()));
        let shutting_down = Arc::new(AtomicBool::new(false));
        let interrupt_requested = Arc::new(AtomicBool::new(false));
        let next_id = Arc::new(AtomicU64::new(1));
        let (raised_tx, raised_rx) = mpsc::channel(16);
        let links = capacity::Links {
            transport: transport.clone(),
            stdin_tx: stdin_tx.clone(),
            shared: shared.clone(),
            interrupt_requested: interrupt_requested.clone(),
            next_id: next_id.clone(),
            raised: raised_tx.clone(),
        };
        // `thread/sample` is Codex 0.165's (ADR-143); an older app-server
        // samples nothing and is never asked for its experimental API.
        let suggestions = spec.prompt_suggestions.clone().filter(|_| {
            crate::prompt_suggestions::version_supported(self.kind(), &install.version)
        });
        // The instruction channel (ADR-244): only for a block the daemon
        // handed over, on a Codex that has `additionalContext`.
        let channel = CodexChannel::new(
            spec.stable_instructions.as_ref(),
            &install.path,
            &install.version,
            spec.resume_id.as_deref().is_some_and(|id| !id.is_empty()),
        );
        let experimental = suggestions.is_some() || channel.is_some();
        // The first turn after a spawn carries the set.
        lock(&shared).instructions_due = channel.is_some();

        let reader = spawn_stdout_reader(
            CodexParser::for_session(&spec),
            crate::worker_lines::Lines::protocol(stdout, child.workload()),
            shared.clone(),
            transport.clone(),
            approvals.clone(),
            interrupt_requested.clone(),
            stdin_tx.clone(),
            events_tx.clone(),
            suggestions.clone(),
            Retries {
                policy: self.capacity,
                links,
                raised: raised_rx,
            },
        );
        let supervisor = transport::Supervisor {
            transport: transport.clone(),
            shutting_down: shutting_down.clone(),
            reader,
            diagnostics: spawn_stderr_reader(stderr, transport.stderr.clone()),
            writer: spawn_stdin_writer(stdin, stdin_rx, transport.clone()),
            events: events_tx,
            shared: shared.clone(),
        };
        let supervisor = tokio::spawn(supervisor.run(child));

        let mut session = CodexSession {
            kind: self.kind(),
            stdin_tx: Some(stdin_tx),
            events_rx: Some(events_rx),
            delivery: Some(delivery),
            supervisor: Some(supervisor),
            pid,
            shutting_down,
            interrupt_requested,
            shared,
            transport,
            approvals,
            next_id,
            raised: raised_tx,
            first_attachments: spec.attachments.clone(),
            first_send: true,
            closed: false,
            channel,
            settings: CodexSettings {
                model: spec.model.clone(),
                runtime_mode: spec.runtime_mode,
                effort: spec.reasoning_effort.clone(),
                fast: spec.fast,
                writable_roots: crate::extra_dirs::writable(&spec.env_overrides),
            },
            catalog: None,
            configured_effort: None,
            // A thread opened with a level carries it; a resumed conversation
            // carries one only if rein named one on it before, which the
            // daemon keeps with the thread across restarts.
            effort_overridden: spec
                .reasoning_effort
                .as_deref()
                .is_some_and(|effort| !effort.trim().is_empty())
                || (spec.effort_named
                    && spec.resume_id.as_deref().is_some_and(|id| !id.is_empty())),
        };

        session.handshake(&spec, experimental).await?;
        Ok(Box::new(session))
    }
}

/// The session returned by [`CodexHarness`].
pub struct CodexSession {
    kind: HarnessKind,
    stdin_tx: Option<mpsc::Sender<Vec<u8>>>,
    events_rx: Option<mpsc::Receiver<HarnessEvent>>,
    /// Reports what the session delivered by itself
    /// ([`HarnessEvent::InstructionsDelivered`]); weak, so it never keeps the
    /// stream open after the process is gone.
    delivery: Option<mpsc::WeakSender<HarnessEvent>>,
    supervisor: Option<tokio::task::JoinHandle<()>>,
    pid: u32,
    shutting_down: Arc<AtomicBool>,
    interrupt_requested: Arc<AtomicBool>,
    shared: Arc<Mutex<SharedState>>,
    transport: Transport,
    approvals: Approvals,
    /// Request ids, shared with the reader's capacity retries.
    next_id: Arc<AtomicU64>,
    /// To the stdout reader, which writes a steer held for a capacity
    /// retry's replacement turn (ADR-212).
    raised: mpsc::Sender<capacity::Raised>,
    first_attachments: Vec<AttachmentRef>,
    first_send: bool,
    closed: bool,
    /// The instruction channel, when the daemon handed over a block and this
    /// Codex takes `additionalContext` (ADR-244).
    channel: Option<CodexChannel>,
    /// Settings the next `turn/start` carries.
    ///
    /// Codex applies model, approval policy, sandbox and reasoning effort per
    /// turn ("this turn and subsequent turns"), so a live thread switch is one
    /// field change followed by the next turn.
    settings: CodexSettings,
    /// What the current model's catalogue says it supports, once fetched.
    catalog: Option<CodexCatalog>,
    /// The `model_reasoning_effort` Codex's config sets for this workspace,
    /// read when the thread opens; what an untouched level means here.
    configured_effort: Option<String>,
    /// Whether this thread may be carrying a level rein named (sent on a
    /// turn, given at open, or from an earlier session). Until it is, a turn
    /// with no level names none and Codex applies its own config.
    effort_overridden: bool,
}

/// The per-model options Codex's `model/list` advertised.
#[derive(Clone, Debug, PartialEq, Eq)]
struct CodexCatalog {
    /// Every model id the catalogue offers, in its own order.
    models: Vec<String>,
    /// Whether the reply had an entry for the thread's model.
    ///
    /// The id list is kept even when it did not (an installed CLI can drop the
    /// model a thread was created on), but the per-model options are then
    /// unknown rather than empty.
    listed: bool,
    /// Reasoning efforts this model accepts.
    efforts: Vec<String>,
    /// The effort the model runs at unless the thread overrides it.
    default_effort: Option<String>,
    /// Whether this model has a fast service tier.
    fast: bool,
    /// Which catalogue models offer a fast tier.
    ///
    /// The reply names each model's options, so the answer for every listed
    /// model is kept, not just the thread's: the daemon persists them and can
    /// then answer a model switch made while no session is live.
    fast_by_model: BTreeMap<String, bool>,
}

/// The thread settings a Codex session applies to each turn.
#[derive(Clone, Debug)]
struct CodexSettings {
    model: String,
    runtime_mode: RuntimeMode,
    effort: Option<String>,
    fast: bool,
    /// The project's other folders the thread may change (ADR-278).
    writable_roots: Vec<PathBuf>,
}

/// What stderr can still tell the daemon if Codex exits without completing
/// the turn. A status notification can change AgentState before turn/started,
/// so the displayed state alone cannot answer this.
#[derive(Clone, Copy, Debug)]
enum ExitLimit {
    Ignore,
    Detect,
    MissingReset,
}

/// State the session exposes from the parser running on the stdout task.
#[derive(Debug)]
struct SharedState {
    session_id: Option<String>,
    model: Option<String>,
    state: AgentState,
    exit_limit: ExitLimit,
    last_turn: Option<TurnReport>,
    touched_paths: Vec<String>,
    turn_id: Option<String>,
    starting: bool,
    /// Provider turn ids, oldest first.
    ///
    /// `thread/revert` names one of these, and `thread/resume` reports the
    /// history again, so a restarted daemon can still land on the same turn.
    turns: Vec<String>,
    /// Each live subagent thread's open turn, which a stop interrupts
    /// (ADR-156).
    child_turns: HashMap<String, String>,
    /// Approvals rein answered since the stdout task last looked, so a
    /// subagent that asked reads as working again.
    answered_approvals: Vec<String>,
    /// The running turn's `turn/start` settings with empty input, which a
    /// capacity retry sends (ADR-212). Never the person's input itself;
    /// cleared when the turn ends.
    retry_params: Option<Value>,
    /// Set while a capacity retry waits for its replacement turn; Stop wakes
    /// it (ADR-212).
    capacity_wake: Option<Arc<tokio::sync::Notify>>,
    /// Steers sent while a capacity retry waited, for its replacement turn
    /// (ADR-212).
    held_steers: capacity::HeldSteers,
    /// A root user item advertises client ids even when the opening
    /// prompt has no tag (clientId: null). Older servers omit the field.
    echoes_client_ids: bool,
    /// Ordinary turn/steer replies only say the input arrived. A user item
    /// with the same client id proves the turn actually took it.
    steer_echoes: HashMap<String, (String, Arc<AtomicBool>)>,
    /// The native turn `send` started, which holds the person's message: the
    /// rewind boundary, even after capacity retries added later turns.
    sent_turn: Option<String>,
    /// The next turn carries the instruction set: the first after a spawn,
    /// and the first after the conversation compacted (ADR-244).
    instructions_due: bool,
    /// The daemon's live-secret check, which a capacity retry asks before
    /// it repeats a held set (council A2).
    instruction_guard: Option<crate::InstructionGuard>,
    private_questions: Option<Arc<dyn crate::PrivateQuestions>>,
}

async fn private_response(
    cards: Arc<dyn crate::PrivateQuestions>,
    rpc_id: &Value,
    params: &Value,
    cancelled: tokio::sync::watch::Receiver<()>,
) -> Value {
    let declined = || {
        protocol::json_rpc_error(
            rpc_id,
            "Private input unavailable or declined. Never ask for secrets in chat.",
        )
    };
    let Some(questions) = params["questions"]
        .as_array()
        .filter(|q| (1..=8).contains(&q.len()))
    else {
        return declined();
    };
    let mut ids = Vec::new();
    let mut fields = Vec::new();
    for question in questions {
        let Some(id) = question["id"].as_str().filter(|id| !id.is_empty()) else {
            return declined();
        };
        let Some(label) = question["question"]
            .as_str()
            .filter(|q| !q.trim().is_empty())
        else {
            return declined();
        };
        if ids.contains(&id) {
            return declined();
        }
        let secret = match question.get("isSecret") {
            None => false,
            Some(Value::Bool(secret)) => *secret,
            _ => return declined(),
        };
        let placeholder = question["options"]
            .as_array()
            .filter(|_| !secret)
            .map(|options| {
                options
                    .iter()
                    .filter_map(|option| option["label"].as_str())
                    .collect::<Vec<_>>()
                    .join(", ")
                    .chars()
                    .take(120)
                    .collect::<String>()
            })
            .filter(|hint| !hint.is_empty());
        fields.push(rein_protocol::SecretRequestField {
            name: format!("q{}", ids.len()),
            label: label.to_owned(),
            placeholder,
            secret,
        });
        ids.push(id);
    }
    let Some(files) = cards
        .ask(fields, cancelled)
        .await
        .filter(|f| f.len() == ids.len())
    else {
        return declined();
    };
    let mut answers = serde_json::Map::new();
    for (id, path) in ids.into_iter().zip(files) {
        let answer = format!(
            "Private input in owner-only file {path}. Read only inside a command, never print it. Deleted after 24 hours."
        );
        answers.insert(id.to_owned(), json!({"answers":[answer]}));
    }
    json!({"id":rpc_id,"result":{"answers":answers}})
}

impl SharedState {
    // The daemon card belongs to the root turn. A child can outlive it,
    // and its request must never receive a file meant for the parent.
    fn private_card(&self, params: &Value) -> Option<Arc<dyn crate::PrivateQuestions>> {
        if params["threadId"].as_str()? != self.session_id.as_deref()?
            || params["turnId"].as_str()? != self.turn_id.as_deref()?
        {
            return None;
        }
        self.private_questions.clone()
    }

    /// Only a successful RPC can take the legacy path. Remove its
    /// registration under the same lock so a late item cannot count twice.
    fn steer_acknowledged(&mut self, id: &str) -> bool {
        if self.echoes_client_ids {
            return false;
        }
        self.steer_echoes.remove(id);
        true
    }

    fn steer_echo(&mut self, frame: &Value) -> Option<HarnessEvent> {
        if !matches!(
            frame["method"].as_str(),
            Some("item/started" | "item/completed")
        ) {
            return None;
        }
        let params = &frame["params"];
        let item = &params["item"];
        if item["type"] != "userMessage"
            || params["threadId"].as_str()? != self.session_id.as_deref()?
        {
            return None;
        }
        self.echoes_client_ids |= item.get("clientId").is_some();
        let id = item["clientId"].as_str()?;
        let (turn, echoed) = self.steer_echoes.get(id)?;
        if params["turnId"].as_str()? != turn || self.turn_id.as_ref() != Some(turn) {
            return None;
        }
        echoed.store(true, Ordering::Release);
        self.steer_echoes.remove(id);
        Some(HarnessEvent::SteerReceipt {
            steer_id: id.to_owned(),
            accepted: true,
        })
    }

    fn new() -> Self {
        Self {
            session_id: None,
            model: None,
            state: AgentState::Idle,
            exit_limit: ExitLimit::Ignore,
            last_turn: None,
            touched_paths: Vec::new(),
            turn_id: None,
            starting: false,
            turns: Vec::new(),
            child_turns: HashMap::new(),
            answered_approvals: Vec::new(),
            retry_params: None,
            capacity_wake: None,
            held_steers: capacity::HeldSteers::default(),
            steer_echoes: HashMap::new(),
            echoes_client_ids: false,
            sent_turn: None,
            instructions_due: false,
            instruction_guard: None,
            private_questions: None,
        }
    }
}

/// What the reader needs to retry a turn that failed at capacity.
struct Retries {
    policy: capacity::CapacityPolicy,
    links: capacity::Links,
    raised: mpsc::Receiver<capacity::Raised>,
}

/// One input to the stdout reader.
enum Inbound<L> {
    /// A line Codex printed.
    Line(L),
    /// What the session raised itself.
    Raised(capacity::Raised),
}

/// How many ended root turns the reader remembers, to drop a repeat of one's
/// `turn/completed` (ADR-212).
const ENDED_TURNS: usize = 16;

type RpcReply = Result<Value, (Option<i64>, String)>;
type Pending = Arc<Mutex<HashMap<String, oneshot::Sender<RpcReply>>>>;
type Approvals = Arc<Mutex<HashMap<String, PendingApproval>>>;

#[derive(Clone, Debug)]
struct PendingApproval {
    rpc_id: Value,
    method: String,
    params: Value,
}

impl CodexSession {
    /// The Codex thread id, for `thread/resume` after a daemon restart.
    pub fn session_id(&self) -> Option<String> {
        lock(&self.shared).session_id.clone()
    }

    /// The model reported by the thread.
    pub fn model(&self) -> Option<String> {
        lock(&self.shared).model.clone()
    }

    /// The current agent-state hint.
    pub fn agent_state(&self) -> AgentState {
        lock(&self.shared).state
    }

    /// The most recent completed turn's fine-grained accounting.
    pub fn last_turn(&self) -> Option<TurnReport> {
        lock(&self.shared).last_turn.clone()
    }

    /// Paths touched by file-change items in this session.
    pub fn touched_paths(&self) -> Vec<String> {
        lock(&self.shared).touched_paths.clone()
    }

    /// The tail of the child's stderr, for error surfaces.
    pub fn stderr_tail(&self) -> String {
        crate::models::stderr_summary(&self.transport.stderr.snapshot()).unwrap_or_default()
    }

    /// The child's process id (also its process-group id on Unix).
    pub fn pid(&self) -> u32 {
        self.pid
    }

    async fn handshake(
        &mut self,
        spec: &SessionSpec,
        experimental: bool,
    ) -> Result<(), HarnessError> {
        self.request("initialize", initialize_params(experimental))
            .await?;
        self.write_frame(json!({ "method": "initialized" })).await?;

        let mut config = mcp_config(spec).unwrap_or_else(|| json!({}));
        config["mcp_optional_startup_grace_ms"] = json!(10_000);
        let mut params = json!({
            "cwd": spec.workspace,
            "approvalPolicy": approval_policy(spec.runtime_mode),
            "approvalsReviewer": "user",
            "sandbox": sandbox_mode(spec.runtime_mode),
        });
        if let Some(model) = model_argument(&spec.model) {
            params["model"] = Value::String(model.to_string());
        }
        if spec.fast {
            params["serviceTier"] = Value::String(FAST_SERVICE_TIER.to_string());
        }
        params["config"] = config;
        if let Some(effort) = spec
            .reasoning_effort
            .as_deref()
            .map(str::trim)
            .filter(|effort| !effort.is_empty())
        {
            // Thread creation has no top-level effort field; the config key is
            // Codex's own `model_reasoning_effort`.
            params["config"]["model_reasoning_effort"] = json!(effort);
        }
        let (method, carries_thread_id) = thread_open_method(spec);
        if carries_thread_id
            && let Some(resume_id) = spec.resume_id.as_deref().filter(|id| !id.is_empty())
        {
            params["threadId"] = Value::String(resume_id.to_string());
        }
        bound_thread_open(spec, method, &mut params);
        let result = self.open_thread(method, params, carries_thread_id).await?;

        let thread_id = result["thread"]["id"]
            .as_str()
            .or_else(|| result["thread"]["sessionId"].as_str())
            .ok_or_else(|| HarnessError::Protocol {
                harness: self.kind,
                message: "codex did not return a thread id".into(),
            })?
            .to_string();
        let model = result["model"]
            .as_str()
            .or_else(|| result["thread"]["model"].as_str())
            .map(str::to_string);

        let resumed_turns: Vec<String> = result["thread"]["turns"]
            .as_array()
            .map(|turns| {
                turns
                    .iter()
                    .filter_map(|turn| turn["id"].as_str().map(str::to_string))
                    .collect()
            })
            .unwrap_or_default();
        {
            let mut shared = lock(&self.shared);
            shared.session_id = Some(thread_id.clone());
            shared.model = model;
            shared.state = AgentState::Idle;
            shared.turns = resumed_turns;
        }

        // A rewind recorded before this start drops the provider turns after
        // the boundary. It runs before the first prompt, so the session the
        // daemon receives really has the edited history. A boundary this
        // conversation does not know is not a success: the caller falls back to
        // the handoff rather than pretending the provider was truncated.
        if let Some(SessionRewind::BeforeTurn { turn }) = spec.rewind.as_ref() {
            let turns = lock(&self.shared).turns.clone();
            let Some(position) = turns.iter().position(|candidate| candidate == turn) else {
                return Err(HarnessError::Unsupported {
                    harness: self.kind,
                    feature: format!(
                        "the provider turn `{turn}` is no longer in this conversation"
                    ),
                });
            };
            self.request(
                "thread/revert",
                json!({ "threadId": thread_id, "beforeTurnId": turn }),
            )
            .await?;
            lock(&self.shared).turns.truncate(position);
        }

        // What an untouched level means for this thread: Codex's configured
        // effort for its workspace. Best effort; with none, the model's own
        // default stands in when a level must be restored.
        self.configured_effort = self.read_configured_effort(&spec.workspace).await;

        // The model catalogue says which efforts and speed tiers this thread
        // can actually use. A failed fetch leaves it unknown; the adapter then
        // does not guess, and the thread keeps its requested values.
        self.refresh_catalog().await;
        if let Some(catalog) = &self.catalog
            && let Some(effort) = self.settings.effort.as_deref()
            && !catalog.efforts.is_empty()
            && !catalog
                .efforts
                .iter()
                .any(|value| value.eq_ignore_ascii_case(effort))
        {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: format!(
                    "reasoning effort `{effort}`; this model offers: {}",
                    catalog.efforts.join(", ")
                ),
            });
        }
        // An unlisted model's fast tier is unknown, so a thread that asks for
        // one is not refused on a guess.
        if let Some(catalog) = &self.catalog
            && catalog.listed
            && self.settings.fast
            && !catalog.fast
        {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "a fast tier for this model".into(),
            });
        }
        Ok(())
    }

    /// Sends the thread-open request, recovering what a stored thread can.
    ///
    /// A thread archived outside rein (`codex archive`) is unarchived once and
    /// opened again: its history is still on disk (t3code #15389). A thread
    /// whose rollout is gone becomes [`HarnessError::ResumeGone`], so the
    /// daemon continues on a fresh thread with the history instead of failing
    /// every send on the same id (ADR-200). Any other failure is unchanged.
    async fn open_thread(
        &mut self,
        method: &str,
        params: Value,
        carries_thread_id: bool,
    ) -> Result<Value, HarnessError> {
        let thread_id = params["threadId"].as_str().map(str::to_owned);
        let Some(thread_id) = thread_id.filter(|_| carries_thread_id) else {
            return self.request(method, params).await;
        };
        let first = self.request(method, params.clone()).await;
        let reply = match first {
            Err(HarnessError::Protocol { ref message, .. }) if thread_is_archived(message) => {
                tracing::info!(
                    target: "rein_harness::codex",
                    "the stored Codex thread is archived; unarchiving it once"
                );
                match self
                    .request("thread/unarchive", json!({ "threadId": thread_id }))
                    .await
                {
                    Ok(_) => self.request(method, params).await,
                    // The archived refusal says more than the unarchive's own.
                    Err(_) => first,
                }
            }
            other => other,
        };
        reply.map_err(|error| match error {
            HarnessError::Protocol { harness, message } if rollout_is_gone(&message) => {
                HarnessError::ResumeGone { harness, message }
            }
            other => other,
        })
    }

    /// The `model_reasoning_effort` Codex's config sets as seen from
    /// `workspace` (project layers included), or `None` when it sets none or
    /// the read fails or is slow.
    async fn read_configured_effort(&mut self, workspace: &Path) -> Option<String> {
        self.request("config/read", json!({ "cwd": workspace.to_string_lossy() }))
            .await
            .ok()
            .and_then(|result| crate::models::codex_config_effort(&result))
    }

    /// Reads `model/list` and records what the current model supports.
    ///
    /// A failed fetch clears the catalogue: the previous model's efforts and
    /// fast tier do not describe the new one, and keeping them would let the
    /// daemon validate a switch against a stale entry. With no catalogue no
    /// value is rejected on a guess.
    async fn refresh_catalog(&mut self) {
        let requested = {
            let named = model_argument(&self.settings.model).map(str::to_string);
            match named {
                Some(model) => Some(model),
                None => {
                    let shared = lock(&self.shared);
                    shared.model.clone()
                }
            }
        };
        let Ok(result) = self.request("model/list", json!({})).await else {
            // A failed fetch clears the catalogue: the previous model's efforts
            // and fast tier do not describe the new one.
            refreshed_catalog(&mut self.catalog, None, requested.as_deref());
            return;
        };
        refreshed_catalog(&mut self.catalog, Some(result), requested.as_deref());
    }

    async fn request(&mut self, method: &str, params: Value) -> Result<Value, HarnessError> {
        let id = Value::from(self.next_id.fetch_add(1, Ordering::SeqCst));
        let key = id_key(&id);
        let (sender, receiver) = oneshot::channel();
        if !self.transport.register(key.clone(), sender) {
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: self.transport.detail().await,
            });
        }

        let frame = json!({ "id": id, "method": method, "params": params });
        let budget = match method {
            "config/read" => CONFIG_READ_TIMEOUT,
            "model/list" => MODEL_LIST_TIMEOUT,
            // A steer that Codex does not take quickly falls back to the
            // queue instead of holding the session for the full budget.
            "turn/steer" => std::time::Duration::from_secs(8),
            _ => REQUEST_TIMEOUT,
        };
        // Include waiting for space in a stalled writer in the deadline.
        let reply = tokio::time::timeout(budget, async {
            if let Err(error) = self.write_frame(frame).await {
                if self.transport.health.is_closed() {
                    return Err(HarnessError::NotSent {
                        harness: self.kind,
                        message: self.transport.detail().await,
                    });
                }
                return Err(error);
            }
            match receiver.await {
                Ok(Ok(value)) => Ok(value),
                Ok(Err((Some(-32601), _))) if method == "thread/inject_items" => {
                    Err(HarnessError::Unsupported {
                        harness: self.kind,
                        feature: method.into(),
                    })
                }
                Ok(Err((_, message))) => Err(HarnessError::Protocol {
                    harness: self.kind,
                    message: format!("codex {method} failed: {message}"),
                }),
                Err(_) => Err(HarnessError::Transport {
                    harness: self.kind,
                    message: format!("codex {method}: {}", self.transport.detail().await),
                }),
            }
        })
        .await;
        lock(&self.transport.pending).remove(&key);
        match reply {
            Ok(result) => result,
            Err(_) => {
                let message = format!("codex {method} timed out after {} s", budget.as_secs());
                if matches!(method, "initialize" | "turn/start") || method.starts_with("thread/") {
                    self.transport
                        .close(TransportCloseKind::Read, message.clone());
                }
                Err(HarnessError::Transport {
                    harness: self.kind,
                    message,
                })
            }
        }
    }

    /// Sends a `turn/start`. One that carries the instruction set and that
    /// Codex refuses for it was not started: it goes again without the field
    /// and with the block in its text, and the channel stays off (ADR-244).
    /// Each delivery is reported to the daemon.
    async fn start_turn(
        &mut self,
        mut params: Value,
        carries_context: bool,
    ) -> Result<Value, HarnessError> {
        let first = self.request("turn/start", params.clone()).await;
        let (result, via) = match first {
            Ok(result) => (result, carries_context.then_some(InstructionsVia::Channel)),
            Err(HarnessError::Protocol { ref message, .. })
                if carries_context
                    && self
                        .channel
                        .as_ref()
                        .is_some_and(|channel| channel.refused_by(message)) =>
            {
                tracing::info!(
                    target: "rein_harness::codex",
                    "codex refused additionalContext; the instructions go in the message"
                );
                // The block is checked once more before it goes in the
                // message (council A2): one that holds a value registered
                // since the refused request was built stays out, and nothing
                // is reported as delivered.
                let inband = self
                    .channel
                    .as_mut()
                    .is_some_and(|channel| channel.refuse(&mut params));
                // A capacity retry (ADR-212) repeats these settings: never
                // with the field this Codex just refused.
                {
                    let mut shared = lock(&self.shared);
                    if shared.retry_params.is_some() {
                        shared.retry_params = Some(capacity::retry_params(&params));
                    }
                }
                // Nothing runs after a refusal: a Stop pressed during it
                // needs no turn to interrupt. One pressed later finds
                // `starting` and is owed to the turn this starts.
                if self.interrupt_requested.load(Ordering::SeqCst) {
                    return Err(HarnessError::NotSent {
                        harness: self.kind,
                        message: "stopped before sending the prompt".into(),
                    });
                }
                let result = self.request("turn/start", params).await?;
                (result, inband.then_some(InstructionsVia::Inband))
            }
            Err(error) => return Err(error),
        };
        if let (Some(via), Some(channel)) = (via, self.channel.as_ref()) {
            let event = HarnessEvent::InstructionsDelivered {
                fp: channel.fp().to_owned(),
                via,
            };
            if let Some(sender) = self.delivery.as_ref().and_then(mpsc::WeakSender::upgrade) {
                let _ = sender.send(event).await;
            }
        }
        Ok(result)
    }

    async fn write_frame(&mut self, frame: Value) -> Result<(), HarnessError> {
        let Some(sender) = &self.stdin_tx else {
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: "codex stdin is closed".into(),
            });
        };
        let bytes = encode_frame(frame)?;
        sender.send(bytes).await.map_err(|_| HarnessError::NotSent {
            harness: self.kind,
            message: "codex writer task has exited".into(),
        })
    }
}

/// The exact response item used for native delivery and byte accounting.
pub fn codex_history_item(role: rein_protocol::MessageRole, text: &str) -> Value {
    // A tool outcome is assistant context. Never elevate historical text to instructions.
    let (role, kind) = match role {
        rein_protocol::MessageRole::User => ("user", "input_text"),
        _ => ("assistant", "output_text"),
    };
    json!({"type":"message","role":role,"content":[{"type":kind,"text":text}]})
}

#[async_trait]
impl HarnessSession for CodexSession {
    fn is_closed(&self) -> bool {
        self.closed || self.transport.health.is_closed()
    }

    fn transport_health(&self) -> Option<TransportHealth> {
        Some(self.transport.health.clone())
    }

    fn process_id(&self) -> Option<u32> {
        Some(self.pid)
    }

    fn kind(&self) -> HarnessKind {
        self.kind
    }

    async fn set_runtime_mode(&mut self, mode: RuntimeMode) -> Result<(), HarnessError> {
        self.settings.runtime_mode = mode;
        Ok(())
    }

    async fn set_model(&mut self, model: &str) -> Result<(), HarnessError> {
        let model = model.trim();
        if model.is_empty() {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "an empty model".into(),
            });
        }
        // The catalogue the session already fetched lists every model Codex
        // offers. Check the requested id against it before switching so a typo
        // is refused here instead of failing the next turn. `default` is the
        // thread's "let Codex pick" alias, not a catalogue entry.
        if self.catalog.is_none() {
            self.refresh_catalog().await;
        }
        if let Some(feature) = unknown_codex_model(self.catalog.as_ref(), model) {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature,
            });
        }
        let previous = self.settings.model.clone();
        self.settings.model = model.to_string();
        self.refresh_catalog().await;
        let catalog = self.catalog.clone();
        let effort = self.settings.effort.clone();
        // A model switch can leave the thread's effort unsupported by the new
        // model; refuse it here rather than send a turn Codex will reject.
        if let Some(catalog) = &catalog
            && let Some(effort) = effort.as_deref()
            && !catalog.efforts.is_empty()
            && !catalog
                .efforts
                .iter()
                .any(|value| value.eq_ignore_ascii_case(effort))
        {
            self.settings.model = previous;
            self.refresh_catalog().await;
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: format!(
                    "model `{model}` with reasoning effort `{effort}`; the model offers: {}",
                    catalog.efforts.join(", ")
                ),
            });
        }
        if let Some(catalog) = &catalog
            && catalog.listed
            && self.settings.fast
            && !catalog.fast
        {
            self.settings.model = previous;
            self.refresh_catalog().await;
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: format!("model `{model}` with fast mode; it has no fast tier"),
            });
        }
        Ok(())
    }

    async fn set_reasoning_effort(&mut self, effort: Option<&str>) -> Result<(), HarnessError> {
        if let Some(effort) = effort
            && let Some(catalog) = &self.catalog
            && !catalog.efforts.is_empty()
            && !catalog
                .efforts
                .iter()
                .any(|value| value.eq_ignore_ascii_case(effort))
        {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: format!(
                    "reasoning effort `{effort}`; this model offers: {}",
                    catalog.efforts.join(", ")
                ),
            });
        }
        self.settings.effort = effort.map(str::to_string);
        Ok(())
    }

    async fn set_fast(&mut self, fast: bool) -> Result<(), HarnessError> {
        if fast
            && let Some(catalog) = &self.catalog
            && catalog.listed
            && !catalog.fast
        {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "a fast tier for this model".into(),
            });
        }
        self.settings.fast = fast;
        Ok(())
    }

    fn controls(&self) -> Option<crate::SessionControls> {
        let catalog = self.catalog.as_ref()?;
        let base = crate::thread_controls(self.kind);
        // A model the catalogue does not list leaves its efforts unknown; the
        // harness-wide list stands in, exactly as it does before the first
        // session, instead of claiming the model offers none. Its fast tier is
        // not guessed from the harness: `None` says the catalogue does not
        // know this model, so the daemon neither offers Fast nor refuses it.
        let (efforts, fast) = if catalog.listed {
            (catalog.efforts.clone(), Some(catalog.fast))
        } else {
            (base.efforts, None)
        };
        Some(crate::SessionControls {
            modes: base.modes,
            models: (!catalog.models.is_empty()).then(|| catalog.models.clone()),
            // A thread that names no model runs whatever Codex's config
            // resolved at startup (the `model` its `thread/start` reply
            // names), which can differ from model/list's own pick: that is
            // reported, so the daemon shows and prices it (never selects it).
            // A named model is the thread's own value, so nothing is reported.
            current_model: if model_argument(&self.settings.model).is_none() {
                lock(&self.shared).model.clone()
            } else {
                None
            },
            // `default` is Codex's own "let the CLI pick" alias; a turn omits
            // the model field for it.
            default_models: vec!["default".to_string()],
            efforts,
            fast,
            fast_by_model: catalog.fast_by_model.clone(),
            switch_mode: true,
            switch_model: true,
            switch_effort: true,
            switch_fast: true,
            // Codex's controls change only on request.
            version: 0,
            // Not an ACP agent: the daemon's ACP default-alias rule ignores it.
            resumes: false,
        })
    }

    async fn inject_history(
        &mut self,
        history: &[(rein_protocol::MessageRole, String)],
    ) -> Result<bool, HarnessError> {
        let thread_id = self.session_id().ok_or_else(|| HarnessError::NotSent {
            harness: self.kind,
            message: "codex session has no thread id".into(),
        })?;
        let items = history
            .iter()
            .map(|(role, text)| codex_history_item(*role, text))
            .collect::<Vec<_>>();
        match self
            .request(
                "thread/inject_items",
                json!({"threadId":thread_id, "items":items}),
            )
            .await
        {
            Ok(_) => Ok(true),
            Err(HarnessError::Unsupported { .. }) => Ok(false),
            Err(error) => Err(error),
        }
    }

    async fn send(&mut self, input: UserInput) -> Result<(), HarnessError> {
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: "session is shut down".into(),
            });
        }

        // Compact now (ADR-245): Codex compacts with `thread/compact/start`,
        // which runs as a turn of its own and reports like one (VT-7). It
        // takes no focus, and carries no attachments or instruction set.
        if crate::compact_command(&input.text).is_some() {
            let thread_id = self.session_id().ok_or_else(|| HarnessError::NotSent {
                harness: self.kind,
                message: "codex session has no thread id".into(),
            })?;
            let before = {
                let mut shared = lock(&self.shared);
                self.interrupt_requested.store(false, Ordering::SeqCst);
                shared.starting = true;
                shared.exit_limit = ExitLimit::Detect;
                std::mem::replace(&mut shared.state, AgentState::Thinking)
            };
            return match self
                .request("thread/compact/start", json!({ "threadId": thread_id }))
                .await
            {
                Ok(_) => Ok(()),
                Err(error) => {
                    let mut shared = lock(&self.shared);
                    shared.starting = false;
                    shared.exit_limit = ExitLimit::Ignore;
                    if shared.state == AgentState::Thinking {
                        shared.state = before;
                    }
                    Err(error)
                }
            };
        }

        let mut attachments = input.attachments;
        if self.first_send {
            self.first_send = false;
            attachments.extend(self.first_attachments.iter().cloned());
        }

        let thread_id = self.session_id().ok_or_else(|| HarnessError::NotSent {
            harness: self.kind,
            message: "codex session has no thread id".into(),
        })?;
        let turn_input = build_turn_input(&input.text, &attachments);
        // The turn carries the thread's current settings: a switch made
        // between turns is in effect from this prompt on, without restarting
        // the conversation.
        let restore = untouched_effort(
            self.effort_overridden,
            self.configured_effort.as_deref(),
            self.catalog.as_ref(),
        );
        let mut params = turn_params(&self.settings, restore.as_deref(), thread_id, turn_input);
        let names_effort = params.get("effort").is_some();
        // The instruction set rides the turn that is due one; taken now, so a
        // compaction reported while the turn runs makes the next one due.
        let due =
            self.channel.is_some() && std::mem::take(&mut lock(&self.shared).instructions_due);
        // Built here, at the write: a block that holds a value rein holds
        // now is withheld (council A2), and the set stays due for the clean
        // block the daemon hands over before the next prompt.
        let entries = self
            .channel
            .as_ref()
            .filter(|_| due)
            .and_then(CodexChannel::entries);
        if due && entries.is_none() && self.channel.as_ref().is_some_and(CodexChannel::applied) {
            lock(&self.shared).instructions_due = true;
        }
        if let Some(entries) = &entries {
            params["additionalContext"] = Value::Object(entries.clone());
        }
        // Mark the turn open before asking: Codex can die right after it
        // acknowledges, and the exit report must then see a turn in flight.
        // `starting` lets a Stop pressed meanwhile wait for the turn id.
        let before = {
            let mut shared = lock(&self.shared);
            self.interrupt_requested.store(false, Ordering::SeqCst);
            shared.starting = true;
            shared.exit_limit = ExitLimit::Detect;
            shared.retry_params = Some(capacity::retry_params(&params));
            std::mem::replace(&mut shared.state, AgentState::Thinking)
        };
        let result = match self.start_turn(params, entries.is_some()).await {
            Ok(result) => result,
            Err(error) => {
                let mut shared = lock(&self.shared);
                shared.starting = false;
                shared.exit_limit = ExitLimit::Ignore;
                shared.retry_params = None;
                if shared.state == AgentState::Thinking {
                    shared.state = before;
                }
                // The set did not reach a started turn; the next one carries
                // it, and nothing was reported as delivered (council A5).
                if due {
                    shared.instructions_due = true;
                }
                return Err(error);
            }
        };
        if names_effort {
            self.effort_overridden = true;
        }

        if let Some(turn_id) = result["turn"]["id"].as_str() {
            let owed = {
                let mut shared = lock(&self.shared);
                shared.turns.push(turn_id.to_string());
                shared.sent_turn = Some(turn_id.to_string());
                // A turn that already failed at capacity and waits for its
                // retry is not running: the retry's turn will be (ADR-212).
                if shared.starting && shared.capacity_wake.is_none() {
                    shared.starting = false;
                    shared.turn_id = Some(turn_id.to_string());
                    shared.state = AgentState::Thinking;
                    self.interrupt_requested.load(Ordering::SeqCst)
                } else {
                    false
                }
            };
            if owed {
                self.interrupt().await?;
            }
        }
        Ok(())
    }

    fn instruction_channel_applied(&self) -> bool {
        self.channel.as_ref().is_some_and(CodexChannel::applied)
    }

    fn instruction_channel_replaces(&self) -> bool {
        // Every set says it supersedes the one given before.
        self.instruction_channel_applied()
    }

    fn instruction_channel_staged(&self) -> bool {
        // The launch set rides the first turn that is due one, and
        // `start_turn` reports it once Codex accepts that turn.
        self.instruction_channel_applied()
    }

    async fn refresh_instructions(
        &mut self,
        block: &crate::StableInstructions,
    ) -> crate::InstructionRefresh {
        let Some(channel) = self.channel.as_mut() else {
            return crate::InstructionRefresh::Unchanged;
        };
        if !channel.refresh(block) {
            return crate::InstructionRefresh::Unchanged;
        }
        // A changed set goes with the next turn (WP05), and is restored as
        // due when that turn does not start. It is only staged: a `/compact`
        // carries no set, a turn can fail to start or its write be
        // cancelled, so the delivery is reported by `start_turn` once a
        // turn that carries it is accepted (council A5).
        lock(&self.shared).instructions_due = true;
        crate::InstructionRefresh::Staged
    }

    fn private_questions(&mut self, cards: Arc<dyn crate::PrivateQuestions>) {
        lock(&self.shared).private_questions = Some(cards);
    }

    fn guard_instructions(&mut self, guard: crate::InstructionGuard) {
        if let Some(channel) = self.channel.as_mut() {
            channel.guard(guard.clone());
        }
        lock(&self.shared).instruction_guard = Some(guard);
    }

    /// The native turn holding the last message rein sent: the one a rewind
    /// to that message drops from. A capacity retry's replacement comes
    /// later and is dropped with it (ADR-212). A resumed session that sent
    /// nothing yet names its newest turn.
    fn provider_turn(&self) -> crate::ProviderTurn {
        let state = lock(&self.shared);
        crate::ProviderTurn {
            turn_id: state
                .sent_turn
                .clone()
                .or_else(|| state.turns.last().cloned()),
            ..crate::ProviderTurn::default()
        }
    }

    async fn steer(&mut self, input: UserInput) -> Result<(), HarnessError> {
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: "session is shut down".into(),
            });
        }
        let thread_id = self.session_id().ok_or_else(|| HarnessError::NotSent {
            harness: self.kind,
            message: "codex session has no thread id".into(),
        })?;
        let expected =
            lock(&self.shared)
                .turn_id
                .clone()
                .ok_or_else(|| HarnessError::Unsupported {
                    harness: self.kind,
                    feature: "steering without a running turn".into(),
                })?;
        let (method, params) =
            steer_request(&thread_id, &expected, &input.text, &input.attachments);
        self.request(method, params).await?;
        Ok(())
    }

    /// A steer sent while a capacity retry waits for its replacement turn
    /// (ADR-212) is held, in order, and pending at once (ADR-183): the wait
    /// can be 30 s, and neither the session lock nor a Stop may wait on it.
    /// It reaches the replacement when that starts, or is declined when the
    /// turn ends without one. Any other steer goes to the running turn.
    async fn steer_tagged(
        &mut self,
        input: UserInput,
        steer_id: &str,
    ) -> Result<crate::SteerWrite, HarnessError> {
        if self.closed || self.shutting_down.load(Ordering::SeqCst) {
            return Err(HarnessError::NotSent {
                harness: self.kind,
                message: "session is shut down".into(),
            });
        }
        // Choose the native turn and register the receipt under the same
        // lock as the capacity check. A replacement cannot slip between.
        let ordinary = {
            let mut state = lock(&self.shared);
            if state.capacity_wake.is_some() || !state.held_steers.is_empty() {
                if state.held_steers.is_closed() {
                    return Err(HarnessError::NotSent {
                        harness: self.kind,
                        message: "codex app-server closed".into(),
                    });
                }
                state.held_steers.push(capacity::HeldSteer {
                    tag: steer_id.to_owned(),
                    input,
                });
                None
            } else {
                let (Some(thread), Some(turn)) = (state.session_id.clone(), state.turn_id.clone())
                else {
                    return Err(HarnessError::NotSent {
                        harness: self.kind,
                        message: "codex has no running turn".into(),
                    });
                };
                let echoed = Arc::new(AtomicBool::new(false));
                state
                    .steer_echoes
                    .insert(steer_id.to_owned(), (turn.clone(), echoed.clone()));
                Some((thread, turn, input, echoed))
            }
        };
        if let Some((thread, turn, input, echoed)) = ordinary {
            let (method, mut params) =
                steer_request(&thread, &turn, &input.text, &input.attachments);
            params["clientUserMessageId"] = Value::String(steer_id.to_owned());
            if let Err(error) = self.request(method, params).await {
                lock(&self.shared).steer_echoes.remove(steer_id);
                if !echoed.load(Ordering::Acquire) {
                    return Err(error);
                }
            } else if lock(&self.shared).steer_acknowledged(steer_id) {
                return Ok(crate::SteerWrite::Delivered);
            }
            return Ok(crate::SteerWrite::Pending);
        }
        // A replacement that started while this one was held takes it now.
        if let Some(stdin_tx) = self.stdin_tx.clone() {
            capacity::deliver_next(&capacity::Links {
                transport: self.transport.clone(),
                stdin_tx,
                shared: self.shared.clone(),
                interrupt_requested: self.interrupt_requested.clone(),
                next_id: self.next_id.clone(),
                raised: self.raised.clone(),
            });
        }
        Ok(crate::SteerWrite::Pending)
    }

    fn interrupt_handle(&self) -> Option<crate::InterruptHandle> {
        let sender = self.stdin_tx.as_ref()?.downgrade();
        let shared = self.shared.clone();
        let interrupt_requested = self.interrupt_requested.clone();
        Some(crate::InterruptHandle::new(move || {
            let shared = shared.clone();
            let interrupt_requested = interrupt_requested.clone();
            let sender = sender.upgrade();
            async move {
                let Some(sender) = sender else { return Ok(()) };
                let (thread, turn) = {
                    let state = lock(&shared);
                    let (Some(thread), Some(turn)) = (&state.session_id, &state.turn_id) else {
                        // A turn/start may still be in flight. Its response or started
                        // notification will supply the target. A capacity retry
                        // still waiting is woken, and starts nothing (ADR-212).
                        if state.starting {
                            interrupt_requested.store(true, Ordering::SeqCst);
                            if let Some(wake) = &state.capacity_wake {
                                wake.notify_one();
                            }
                        }
                        return Ok(());
                    };
                    interrupt_requested.store(true, Ordering::SeqCst);
                    (thread.clone(), turn.clone())
                };
                send_interrupt(&sender, &thread, &turn).await
            }
        }))
    }

    async fn respond_approval(
        &mut self,
        approval_id: &str,
        decision: ApprovalDecision,
        option_id: Option<&str>,
    ) -> Result<(), HarnessError> {
        let pending = lock(&self.approvals).remove(approval_id);
        let Some(pending) = pending else {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: format!(
                    "answering approval {approval_id}; it is unknown or already answered"
                ),
            });
        };
        let frame = approval_response(
            &pending.rpc_id,
            &pending.method,
            &pending.params,
            decision,
            option_id,
        );
        self.write_frame(frame).await?;
        lock(&self.shared)
            .answered_approvals
            .push(approval_id.to_owned());
        Ok(())
    }

    async fn stop_native_subagent(&mut self, task_id: &str) -> Result<(), HarnessError> {
        // A subagent is its own Codex thread: interrupting its open turn
        // stops it, and the parent hears `subAgentActivity` `interrupted`.
        let turn = lock(&self.shared).child_turns.get(task_id).cloned();
        let Some(turn) = turn else {
            return Err(HarnessError::Unsupported {
                harness: self.kind,
                feature: "stopping a subagent that is not working".into(),
            });
        };
        self.request(
            "turn/interrupt",
            json!({ "threadId": task_id, "turnId": turn }),
        )
        .await
        .map(|_| ())
    }

    fn events(&mut self) -> BoxStream<'static, HarnessEvent> {
        match self.events_rx.take() {
            Some(receiver) => ReceiverStream::new(receiver).boxed(),
            None => futures::stream::empty().boxed(),
        }
    }

    fn session_id(&self) -> Option<String> {
        CodexSession::session_id(self)
    }

    fn agent_state(&self) -> AgentState {
        CodexSession::agent_state(self)
    }

    fn last_turn(&self) -> Option<TurnReport> {
        CodexSession::last_turn(self)
    }

    fn touched_paths(&self) -> Vec<String> {
        CodexSession::touched_paths(self)
    }

    fn stderr_tail(&self) -> String {
        CodexSession::stderr_tail(self)
    }

    async fn shutdown(&mut self) -> Result<(), HarnessError> {
        if self.closed {
            return Ok(());
        }
        self.closed = true;
        self.shutting_down.store(true, Ordering::SeqCst);

        self.transport.health.close();
        self.stdin_tx.take();
        if !self.transport.reaped() {
            signal_group(self.pid, GroupSignal::Terminate);
        }

        if let Some(mut supervisor) = self.supervisor.take() {
            match tokio::time::timeout(SHUTDOWN_GRACE, &mut supervisor).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(target: "rein_harness::codex", %error, "codex supervisor task failed");
                }
                Err(_) => {
                    if !self.transport.reaped() {
                        signal_group(self.pid, GroupSignal::Kill);
                    }
                    match tokio::time::timeout(KILL_GRACE, &mut supervisor).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            tracing::warn!(target: "rein_harness::codex", %error, "codex supervisor task failed after kill");
                        }
                        Err(_) => supervisor.abort(),
                    }
                }
            }
        }
        Ok(())
    }
}

impl Drop for CodexSession {
    fn drop(&mut self) {
        if self.closed {
            return;
        }
        self.shutting_down.store(true, Ordering::SeqCst);
        if !self.transport.reaped() {
            signal_group(self.pid, GroupSignal::Kill);
        }
    }
}

/// The `initialize` request's parameters.
///
/// `thread/sample` and `turn/start.additionalContext` are part of the
/// app-server's experimental API, which a client has to ask for; only a
/// session that samples suggested prompts (ADR-143) or carries an instruction
/// block (ADR-244) does, so every other session keeps the stable surface it
/// always had.
fn initialize_params(experimental: bool) -> Value {
    let mut params = json!({
        "clientInfo": {
            "name": "rein",
            "version": env!("CARGO_PKG_VERSION"),
        }
    });
    if experimental {
        params["capabilities"] = json!({ "experimentalApi": true });
    }
    params
}

/// How long one `thread/sample` may take before it is given up. A suggestion
/// that arrives later than this is no longer one anybody waits for.
const SAMPLE_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(60);

/// The `thread/sample` parameters that predict the next prompt after
/// `turn_id` (T3 Code's request: a low-effort, cached fork of the loaded
/// conversation, which Codex refuses once a newer turn has started).
fn sample_params(thread_id: &str, turn_id: &str) -> Value {
    json!({
        "threadId": thread_id,
        "expectedTurnId": turn_id,
        "prompt": crate::prompt_suggestions::CODEX_SAMPLE_PROMPT,
        "effort": "low",
    })
}

/// The root thread's completed turn a suggestion may be sampled after: its
/// thread and turn id, when `value` is that `turn/completed` notification.
fn completed_root_turn(value: &Value, root: Option<&str>) -> Option<(String, String)> {
    if value["method"].as_str() != Some("turn/completed") {
        return None;
    }
    let params = &value["params"];
    if params["turn"]["status"].as_str() != Some("completed") {
        return None;
    }
    let thread_id = params["threadId"].as_str()?;
    // A turn of one of Codex's own subagents has no one typing after it.
    if root.is_some_and(|root| root != thread_id) {
        return None;
    }
    let turn_id = params["turn"]["id"].as_str()?;
    Some((thread_id.to_owned(), turn_id.to_owned()))
}

/// Asks Codex for the person's likely next message and reports it (ADR-143).
///
/// Best effort: a refusal (a newer turn started, an app-server that lost the
/// thread) or a timeout reports nothing. The request runs on its own task, so
/// the reader keeps reading the reply it waits for.
fn spawn_prompt_sample(
    request_id: String,
    thread_id: String,
    turn_id: String,
    transport: Transport,
    stdin_tx: mpsc::Sender<Vec<u8>>,
    events_tx: mpsc::Sender<HarnessEvent>,
) {
    tokio::spawn(async move {
        let id = Value::String(request_id);
        let key = id_key(&id);
        let (sender, receiver) = oneshot::channel();
        if !transport.register(key.clone(), sender) {
            return;
        }
        let frame = json!({
            "id": id,
            "method": "thread/sample",
            "params": sample_params(&thread_id, &turn_id),
        });
        let sent = match encode_frame(frame) {
            Ok(bytes) => stdin_tx.send(bytes).await.is_ok(),
            Err(_) => false,
        };
        if !sent {
            lock(&transport.pending).remove(&key);
            return;
        }
        let reply = match tokio::time::timeout(SAMPLE_TIMEOUT, receiver).await {
            Ok(Ok(Ok(reply))) => reply,
            Ok(Ok(Err(_))) => {
                tracing::debug!(target: "rein_harness::codex", "codex did not sample a suggested prompt");
                return;
            }
            Ok(Err(_)) => return,
            Err(_) => {
                lock(&transport.pending).remove(&key);
                return;
            }
        };
        // The daemon drops a repeat of a prompt sent with attachments: it
        // knows the person's own words, before any memory or handoff block.
        if let Some(text) = reply["text"]
            .as_str()
            .and_then(crate::prompt_suggestions::clean)
        {
            // The turn it was asked after travels with it: a reply that
            // arrives after a newer turn ended must not become that turn's.
            let _ = events_tx
                .send(HarnessEvent::PromptSuggestion {
                    text,
                    turn_id: Some(turn_id),
                })
                .await;
        }
    });
}

#[allow(clippy::too_many_arguments)]
fn spawn_stdout_reader(
    mut parser: CodexParser,
    mut lines: crate::worker_lines::Lines<tokio::process::ChildStdout>,
    shared: Arc<Mutex<SharedState>>,
    transport: Transport,
    approvals: Approvals,
    interrupt_requested: Arc<AtomicBool>,
    stdin_tx: mpsc::Sender<Vec<u8>>,
    events_tx: mpsc::Sender<HarnessEvent>,
    suggestions: Option<crate::PromptSuggestions>,
    retries: Retries,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut subagents = subagents::CodexSubagentTracker::default();
        let mut private = HashMap::new();
        let mut samples: u64 = 0;
        let mut stray = 0;
        let mut total_stray = 0_u64;
        let mut last_frame = tokio::time::Instant::now();
        // Capacity retries of the running turn so far (ADR-212).
        let mut capacity_attempts = 0_u32;
        let Retries {
            policy,
            links,
            raised: mut raised_rx,
        } = retries;
        // Root turns that ended, newest last: Codex repeating one's
        // `turn/completed` must neither schedule a second retry nor end a
        // later turn (ADR-212).
        let mut ended_turns: VecDeque<String> = VecDeque::new();
        // A root completion waiting for the answer to a steer being written
        // to a capacity retry's replacement, which belongs to that turn.
        let mut held_completion: Option<HarnessEvent> = None;
        // Why stdout stopped, applied once what the turn still owes is out.
        let mut close: Option<(TransportCloseKind, String)> = None;
        loop {
            let inbound = tokio::select! {
                biased;
                result = lines.next_line() => Inbound::Line(result),
                Some(raised) = raised_rx.recv() => Inbound::Raised(raised),
                _ = transport.stdout_idle_after_exit(last_frame) => break,
            };
            let (read, synthetic) = match inbound {
                Inbound::Line(read) => (read, false),
                // Only a retry that ended without a replacement raises one:
                // the root turn's own `turn/completed`, read like Codex's.
                Inbound::Raised(capacity::Raised::Frame(frame)) => {
                    (Ok(Some(frame.to_string())), true)
                }
                Inbound::Raised(capacity::Raised::SteerAnswered { tag, receipt }) => {
                    let mut events: Vec<HarnessEvent> = {
                        let mut state = lock(&shared);
                        let retry_waits = state.capacity_wake.is_some();
                        let mut events: Vec<HarnessEvent> = state
                            .held_steers
                            .answered(&tag, receipt, retry_waits)
                            .into_iter()
                            .collect();
                        // The turn ended while this one was written: the
                        // rest are declined, then its end goes out.
                        if held_completion.is_some() && !state.held_steers.sending() {
                            events.extend(state.held_steers.decline_unsent());
                            events.extend(held_completion.take());
                        }
                        events
                    };
                    if publish(&events_tx, &interrupt_requested, &mut events).await {
                        return;
                    }
                    capacity::deliver_next(&links);
                    continue;
                }
            };
            let line = match read {
                Ok(Some(line)) => line,
                Ok(None) => {
                    close = Some((TransportCloseKind::Eof, "codex stdout closed".into()));
                    break;
                }
                Err(error) => {
                    close = Some((
                        TransportCloseKind::Read,
                        format!("failed reading codex stdout: {error}"),
                    ));
                    break;
                }
            };

            // Wrappers can print banners or diagnostics on stdout. Do not
            // forward them to the thread or put their contents in the log.
            let Some(value) = serde_json::from_str::<Value>(&line).ok().filter(|frame| {
                frame["method"].is_string()
                    || ((frame["id"].is_number() || frame["id"].is_string())
                        && (frame.get("result").is_some() || frame.get("error").is_some()))
            }) else {
                stray += 1;
                // A wrapper can print a banner between every pair of frames.
                // Only the consecutive count resets after valid output.
                total_stray += 1;
                if matches!(total_stray, 1 | 10 | 50 | 100) {
                    tracing::warn!(
                        total_stray,
                        consecutive = stray,
                        "Ignoring non-RPC output from Codex"
                    );
                } else {
                    tracing::debug!(
                        total_stray,
                        consecutive = stray,
                        "Ignoring non-RPC output from Codex"
                    );
                }
                if stray >= 100 {
                    close = Some((
                        TransportCloseKind::Read,
                        "Codex sent 100 consecutive lines without a JSON-RPC frame".into(),
                    ));
                    break;
                }
                continue;
            };
            stray = 0;
            last_frame = tokio::time::Instant::now();

            // A compaction may have dropped the instruction set; the next
            // turn sends it again (Codex records an identical set once).
            if value["method"].is_string() {
                let mut state = lock(&shared);
                if compaction_notice(&value, state.session_id.as_deref()) {
                    state.instructions_due = true;
                }
            }

            // A subagent rein answered for is working again.
            let answered = std::mem::take(&mut lock(&shared).answered_approvals);
            let mut answered_events: Vec<HarnessEvent> = answered
                .iter()
                .filter_map(|approval_id| subagents.note_answered(approval_id))
                .collect();
            if publish(&events_tx, &interrupt_requested, &mut answered_events).await {
                return;
            }

            if let Some(method) = value["method"].as_str() {
                if let Some(rpc_id) = value.get("id") {
                    let params = value.get("params").cloned().unwrap_or(Value::Null);
                    if protocol::asks_for_secret(method, &params)
                        && let Some(cards) = lock(&shared).private_card(&params)
                    {
                        // A duplicate RPC joins the original card. The reader
                        // must stay free to handle Stop or a withdrawal.
                        private.entry(rpc_id.to_string()).or_insert_with(|| {
                            let (cancel, cancelled) = tokio::sync::watch::channel(());
                            let id = rpc_id.clone();
                            let writer = stdin_tx.downgrade();
                            tokio::spawn(async move {
                                let frame =
                                    private_response(cards, &id, &params, cancelled.clone()).await;
                                if let Ok(bytes) = encode_frame(frame)
                                    && let Some(writer) = writer.upgrade()
                                    && let Ok(slot) = writer.reserve().await
                                    && cancelled.has_changed().is_ok()
                                {
                                    slot.send(bytes);
                                }
                            });
                            cancel
                        });
                        continue;
                    }
                    if let Some(mut request) = approval_from_request(method, &params) {
                        // A subagent's thread asks on the parent's card,
                        // naming the subagent (ADR-156).
                        let asker = params["threadId"]
                            .as_str()
                            .filter(|thread| subagents.knows(thread))
                            .map(str::to_owned);
                        // The request names only the item; the item said
                        // which files.
                        if method == "item/fileChange/requestApproval" {
                            let item_id = params["itemId"].as_str().unwrap_or_default();
                            let files = match asker.as_deref() {
                                Some(thread) => subagents.open_file_changes(thread, item_id),
                                None => parser.open_file_changes(item_id),
                            };
                            request.prompt = protocol::file_change_prompt(&params, files);
                        }
                        lock(&approvals).insert(
                            request.approval_id.clone(),
                            PendingApproval {
                                rpc_id: rpc_id.clone(),
                                method: request.method.clone(),
                                params,
                            },
                        );
                        lock(&shared).state = AgentState::AwaitingApproval;
                        if let Some(thread) = asker.as_deref()
                            && let Some(view) = subagents.note_asked(thread, &request.approval_id)
                            && events_tx.send(view).await.is_err()
                        {
                            return;
                        }
                        let mut event = request.event();
                        if let HarnessEvent::ApprovalRequested {
                            native_subagent, ..
                        } = &mut event
                        {
                            *native_subagent = asker;
                        }
                        if events_tx.send(event).await.is_err() {
                            return;
                        }
                    } else {
                        let frame = if protocol::asks_for_secret(method, &params) {
                            approval_response(rpc_id, method, &params, ApprovalDecision::Deny, None)
                        } else {
                            json!({
                                "id": rpc_id,
                                "error": {
                                    "code": -32601,
                                    "message": format!("rein does not implement {method}"),
                                }
                            })
                        };
                        if let Ok(bytes) = encode_frame(frame) {
                            let _ = stdin_tx.send(bytes).await;
                        }
                    }
                    continue;
                }

                // Server request ids are scoped to the connection, including
                // requests from child threads. Match the JSON type as well.
                if method == "serverRequest/resolved" {
                    let request_id = &value["params"]["requestId"];
                    private.remove(&request_id.to_string());
                    let withdrawn = {
                        let mut pending = lock(&approvals);
                        let id = pending.iter().find_map(|(id, request)| {
                            (&request.rpc_id == request_id).then(|| id.clone())
                        });
                        if let Some(id) = &id {
                            pending.remove(id);
                        }
                        id
                    };
                    if let Some(approval_id) = withdrawn {
                        let mut events: Vec<_> =
                            subagents.note_answered(&approval_id).into_iter().collect();
                        events.push(HarnessEvent::ApprovalWithdrawn { approval_id });
                        if publish(&events_tx, &interrupt_requested, &mut events).await {
                            return;
                        }
                    }
                    continue;
                }

                // A subagent's own thread is not this session's turn: its
                // notifications only update the subagent (ADR-156).
                let own = parser
                    .session_id()
                    .map(str::to_owned)
                    .or_else(|| lock(&shared).session_id.clone());
                // The root turn's end, keyed on its native turn (ADR-212):
                // a repeat of an ended turn's completion, or one that names
                // no new turn while a retry waits, is dropped before the
                // parser, so it schedules no second retry and never ends the
                // replacement. A frame the session raised itself is the end.
                let root_completion = (method == "turn/completed"
                    && value["params"]["threadId"]
                        .as_str()
                        .is_none_or(|thread| Some(thread) == own.as_deref()))
                .then(|| value["params"]["turn"]["id"].as_str().map(str::to_owned));
                if let Some(turn) = &root_completion
                    && !synthetic
                {
                    let stale = {
                        let state = lock(&shared);
                        match turn {
                            Some(turn) => {
                                ended_turns.contains(turn)
                                    || (state.capacity_wake.is_some() && state.turns.contains(turn))
                            }
                            None => state.capacity_wake.is_some(),
                        }
                    };
                    if stale {
                        tracing::debug!(
                            target: "rein_harness::codex",
                            turn = turn.as_deref().unwrap_or_default(),
                            "Ignoring a repeated turn/completed"
                        );
                        continue;
                    }
                }
                // A root turn that fails at capacity continues on a retry
                // while retries are left and nobody pressed Stop (ADR-212).
                // A frame the session raised itself is a retry's end.
                parser.set_capacity_retry(
                    !synthetic
                        && own.is_some()
                        && capacity_attempts < policy.max_attempts
                        && !interrupt_requested.load(Ordering::SeqCst)
                        && lock(&shared).retry_params.is_some(),
                );
                let mut events = match subagents.route(own.as_deref(), &value, chrono::Utc::now()) {
                    subagents::Route::Child(mut events) => {
                        if let Some(thread) = value["params"]["threadId"].as_str() {
                            let mut state = lock(&shared);
                            match subagents.child_turn(thread) {
                                Some(turn) => {
                                    state.child_turns.insert(thread.to_owned(), turn.to_owned());
                                }
                                None => {
                                    state.child_turns.remove(thread);
                                }
                            }
                        }
                        forget_withdrawn_approvals(&approvals, &events);
                        if publish(&events_tx, &interrupt_requested, &mut events).await {
                            return;
                        }
                        continue;
                    }
                    subagents::Route::Parent(views) => {
                        let mut events = parser.push_value(&value);
                        if matches!(method, "item/started" | "item/completed")
                            && value["params"]["item"]["type"] == "userMessage"
                        {
                            events.extend(lock(&shared).steer_echo(&value));
                        }
                        events.extend(views);
                        if let Some(Some(turn)) = &root_completion
                            && !ended_turns.contains(turn)
                        {
                            if ended_turns.len() == ENDED_TURNS {
                                ended_turns.pop_front();
                            }
                            ended_turns.push_back(turn.clone());
                        }
                        events
                    }
                };
                // The turn stays open: the failed attempt's own approvals
                // are dead (a subagent's thread keeps working and asking),
                // and the turn shows the retry it waits on.
                let continuation = parser.take_capacity_failure().map(|failure| {
                    capacity_attempts += 1;
                    let delay = policy.delay(capacity_attempts);
                    let mut withdrawn = Vec::new();
                    lock(&approvals).retain(|id, pending| {
                        let root = pending.params["threadId"]
                            .as_str()
                            .is_none_or(|thread| Some(thread) == own.as_deref());
                        if root {
                            withdrawn.push(id.clone());
                        }
                        !root
                    });
                    events.extend(
                        withdrawn
                            .into_iter()
                            .map(|approval_id| HarnessEvent::ApprovalWithdrawn { approval_id }),
                    );
                    events.push(capacity::notice(
                        &failure,
                        capacity_attempts,
                        &policy,
                        delay,
                    ));
                    (failure, delay, Arc::new(tokio::sync::Notify::new()))
                });
                if events
                    .iter()
                    .any(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
                {
                    capacity_attempts = 0;
                }
                let (owed, declined, hold, replacement_started) = {
                    let mut state = lock(&shared);
                    if let Some(session_id) = parser.session_id() {
                        state.session_id = Some(session_id.to_string());
                    }
                    if let Some(model) = parser.model() {
                        state.model = Some(model.to_string());
                    }
                    let mut owed = None;
                    let mut declined = Vec::new();
                    let mut hold = false;
                    let mut replacement_started = false;
                    if root_completion.is_some() {
                        private.clear();
                        state.steer_echoes.clear();
                    }
                    if let Some((_, _, wake)) = &continuation {
                        // Between the attempts the turn is starting, as in
                        // `send`: a Stop now ends the wait, and the
                        // replacement becomes the turn Stop and steer name.
                        state.turn_id = None;
                        state.starting = true;
                        state.capacity_wake = Some(wake.clone());
                    } else if events
                        .iter()
                        .any(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
                    {
                        state.turn_id = None;
                        state.starting = false;
                        state.capacity_wake = None;
                        state.retry_params = None;
                        // Steers held for a replacement that never came are
                        // declined; one being written holds the end until
                        // Codex answers it (ADR-212).
                        declined = state.held_steers.decline_unsent();
                        hold = state.held_steers.sending();
                    } else if let Some(turn_id) = parser.turn_id() {
                        if state.starting && interrupt_requested.load(Ordering::SeqCst) {
                            owed = state
                                .session_id
                                .clone()
                                .map(|thread| (thread, turn_id.to_owned()));
                        }
                        state.starting = false;
                        state.turn_id = Some(turn_id.to_owned());
                        // A capacity retry's replacement started: it is one
                        // of the conversation's provider turns, which a
                        // revert can name.
                        if state.capacity_wake.take().is_some() {
                            if !state.turns.iter().any(|turn| turn == turn_id) {
                                state.turns.push(turn_id.to_owned());
                            }
                            replacement_started = true;
                        }
                    }
                    state.state = parser.agent_state();
                    for event in &events {
                        match event {
                            HarnessEvent::TurnCompleted { .. }
                            | HarnessEvent::Error { .. }
                            | HarnessEvent::LimitHit {
                                reset_at: Some(_), ..
                            } => {
                                state.exit_limit = ExitLimit::Ignore;
                            }
                            HarnessEvent::LimitHit { reset_at: None, .. }
                                if matches!(state.exit_limit, ExitLimit::Detect) =>
                            {
                                state.exit_limit = ExitLimit::MissingReset;
                            }
                            _ => {}
                        }
                    }
                    state.touched_paths = parser.touched_paths().to_vec();
                    state.last_turn = parser.last_turn().cloned();
                    (owed, declined, hold, replacement_started)
                };
                if let Some((thread, turn)) = owed {
                    let _ = send_interrupt(&stdin_tx, &thread, &turn).await;
                }
                forget_finished_turn_approvals(&approvals, &events);
                forget_withdrawn_approvals(&approvals, &events);
                // A steer's receipt goes ahead of the completion it affects.
                if let Some(index) = events
                    .iter()
                    .position(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
                {
                    if hold {
                        held_completion = Some(events.remove(index));
                    }
                    events.splice(index..index, declined);
                }
                if publish(&events_tx, &interrupt_requested, &mut events).await {
                    return;
                }
                if replacement_started {
                    capacity::deliver_next(&links);
                }
                if let Some((failure, delay, wake)) = continuation {
                    let (thread_id, params) = {
                        let state = lock(&shared);
                        (state.session_id.clone(), state.retry_params.clone())
                    };
                    if let (Some(thread_id), Some(params)) = (thread_id.or(own), params) {
                        capacity::spawn(
                            links.clone(),
                            capacity::Retry {
                                delay,
                                thread_id,
                                failed_turn: value["params"]["turn"]["id"]
                                    .as_str()
                                    .map(str::to_owned),
                                failure,
                                params,
                                wake,
                            },
                        );
                    }
                }
                // A turn the person stopped is not one to predict from:
                // `publish` marks it interrupted when a stop was asked for.
                let completed = events.iter().any(|event| {
                    matches!(
                        event,
                        HarnessEvent::TurnCompleted {
                            status: TurnStatus::Completed,
                            ..
                        }
                    )
                });
                let root = lock(&shared).session_id.clone();
                if completed
                    && let Some(gate) = &suggestions
                    && let Some((thread_id, turn_id)) = completed_root_turn(&value, root.as_deref())
                    && gate.allow()
                {
                    samples += 1;
                    spawn_prompt_sample(
                        format!("rein-sample-{samples}"),
                        thread_id,
                        turn_id,
                        transport.clone(),
                        stdin_tx.clone(),
                        events_tx.clone(),
                    );
                }
                continue;
            }

            if value.get("id").is_some() {
                resolve_response(&transport.pending, &value);
            }
        }
        // Stdout ended: what the turn still owes goes out before the close
        // is reported. A capacity notice whose turn never completed is shown
        // as it would have been, and steers held for a replacement that can
        // no longer start are declined (ADR-212).
        let mut events = parser.take_held_notice();
        events.extend(lock(&shared).held_steers.close());
        events.extend(held_completion.take());
        let _ = publish(&events_tx, &interrupt_requested, &mut events).await;
        if let Some((kind, message)) = close {
            transport.close(kind, message);
        }
    })
}

/// Drops the approvals a finished turn never had answered (ADR-123).
///
/// An approval is a request inside one turn; once Codex reports the turn
/// complete (or interrupted) it no longer waits for the answer, and the entry
/// would otherwise stay for the life of the session.
fn forget_finished_turn_approvals(approvals: &Approvals, events: &[HarnessEvent]) {
    if events
        .iter()
        .any(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
    {
        lock(approvals).clear();
    }
}

/// Drops the approvals a stopped or finished subagent was still asking.
fn forget_withdrawn_approvals(approvals: &Approvals, events: &[HarnessEvent]) {
    for event in events {
        if let HarnessEvent::ApprovalWithdrawn { approval_id } = event {
            lock(approvals).remove(approval_id);
        }
    }
}

async fn publish(
    events_tx: &mpsc::Sender<HarnessEvent>,
    interrupt_requested: &AtomicBool,
    events: &mut [HarnessEvent],
) -> bool {
    let completed = events
        .iter()
        .any(|event| matches!(event, HarnessEvent::TurnCompleted { .. }));
    if completed && interrupt_requested.swap(false, Ordering::SeqCst) {
        for event in events.iter_mut() {
            if let HarnessEvent::TurnCompleted { status, .. } = event {
                *status = TurnStatus::Interrupted;
            }
        }
    }
    for event in events.iter_mut() {
        if events_tx.send(event.clone()).await.is_err() {
            return true;
        }
    }
    false
}

fn resolve_response(pending: &Pending, value: &Value) {
    let Some(id) = value.get("id") else {
        return;
    };
    let Some(sender) = lock(pending).remove(&id_key(id)) else {
        return;
    };
    if let Some(error) = value.get("error") {
        let message = crate::context::provider_error(error, "unspecified JSON-RPC error");
        let _ = sender.send(Err((error["code"].as_i64(), message)));
    } else {
        let _ = sender.send(Ok(value.get("result").cloned().unwrap_or(Value::Null)));
    }
}

fn spawn_stderr_reader(
    stderr: tokio::process::ChildStderr,
    ring: crate::claude_code::process::StderrRing,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        let mut lines = crate::worker_lines::Lines::stderr(stderr);
        loop {
            match lines.next_line().await {
                Ok(Some(line)) => ring.push(&line),
                Ok(None) => break,
                Err(error) => {
                    ring.push(&format!("failed reading codex stderr: {error}"));
                    break;
                }
            }
        }
    })
}

fn spawn_stdin_writer(
    mut stdin: tokio::process::ChildStdin,
    mut frames: mpsc::Receiver<Vec<u8>>,
    transport: Transport,
) -> tokio::task::JoinHandle<()> {
    tokio::spawn(async move {
        while let Some(frame) = frames.recv().await {
            if let Err(error) = async {
                stdin.write_all(&frame).await?;
                stdin.flush().await
            }
            .await
            {
                transport.close(
                    TransportCloseKind::Write,
                    format!("failed writing to codex stdin: {error}"),
                );
                break;
            }
        }
    })
}

// Stop does not wait on the request map. The turn/completed notification
// confirms it. A stale turn id can never signal the entire app-server.
async fn send_interrupt(
    sender: &mpsc::Sender<Vec<u8>>,
    thread: &str,
    turn: &str,
) -> Result<(), HarnessError> {
    let bytes = encode_frame(
        json!({"id":format!("rein-stop-{}",rand::random::<u64>()),"method":"turn/interrupt","params":{"threadId":thread,"turnId":turn}}),
    )?;
    sender
        .send(bytes)
        .await
        .map_err(|_| HarnessError::Transport {
            harness: HarnessKind::Codex,
            message: "Codex interrupt writer closed".into(),
        })
}

fn encode_frame(frame: Value) -> Result<Vec<u8>, HarnessError> {
    let mut bytes = serde_json::to_vec(&frame).map_err(|error| HarnessError::Protocol {
        harness: HarnessKind::Codex,
        message: format!("failed to encode a codex frame: {error}"),
    })?;
    bytes.push(b'\n');
    Ok(bytes)
}

fn id_key(id: &Value) -> String {
    match id {
        Value::String(text) => format!("s:{text}"),
        Value::Number(number) => format!("n:{number}"),
        other => format!("o:{other}"),
    }
}

/// The app-server method that opens this session, and whether it names a
/// `threadId`.
///
/// Whether Codex refused to open a thread because its rollout is gone.
///
/// Codex says "no rollout found for thread id <id>" when the stored file was
/// deleted, or `CODEX_HOME` changed. Only that exact phrase counts: a broader
/// match ("not found") would throw away a conversation that could have been
/// resumed (a missing model, a missing MCP server).
fn rollout_is_gone(message: &str) -> bool {
    message.to_ascii_lowercase().contains("no rollout found")
}

/// Whether Codex refused to open a thread because it is archived.
///
/// Codex names the session and the fix: "session <id> is archived" and
/// "run `codex unarchive`" (t3code #15389).
fn thread_is_archived(message: &str) -> bool {
    let message = message.to_ascii_lowercase();
    if message.contains("codex unarchive") {
        return true;
    }
    let words: Vec<&str> = message.split_whitespace().collect();
    words.windows(4).any(|window| {
        window[0] == "session"
            && window[2] == "is"
            && window[3].trim_end_matches(|c: char| !c.is_ascii_alphanumeric()) == "archived"
    })
}

/// `thread/fork` is Codex's own fork: it loads the named thread from disk,
/// copies it into a new one, and leaves the source untouched. `native_fork`
/// only applies to a resume, because a fresh thread has nothing to fork.
fn thread_open_method(spec: &SessionSpec) -> (&'static str, bool) {
    let resuming = spec.resume_id.as_deref().is_some_and(|id| !id.is_empty());
    match (resuming, spec.native_fork) {
        (true, true) => ("thread/fork", true),
        (true, false) => ("thread/resume", true),
        (false, _) => ("thread/start", false),
    }
}

/// Applies the thread-open method's own bound to its params.
///
/// `thread/fork` takes `lastTurnId`: Codex copies the conversation through that
/// turn and omits everything after it, even when the source thread has moved on
/// since the fork was made. A resume continues the one thread and has nothing
/// to bound.
fn bound_thread_open(spec: &SessionSpec, method: &str, params: &mut Value) {
    if method != "thread/fork" {
        return;
    }
    if let Some(turn_id) = spec
        .native_fork_turn
        .as_deref()
        .filter(|turn| !turn.is_empty())
    {
        params["lastTurnId"] = Value::String(turn_id.to_string());
    }
}

fn model_argument(model: &str) -> Option<&str> {
    let model = model.trim();
    if model.is_empty() || model == "default" {
        None
    } else {
        Some(model)
    }
}

/// The Codex `approvalPolicy` value for a thread's autonomy setting.
fn approval_policy(runtime_mode: RuntimeMode) -> &'static str {
    match runtime_mode {
        RuntimeMode::ApprovalRequired | RuntimeMode::Plan => "untrusted",
        RuntimeMode::AutoAcceptEdits => "on-request",
        RuntimeMode::FullAccess => "never",
    }
}

/// The Codex `sandbox` value for a thread's autonomy setting.
fn sandbox_mode(runtime_mode: RuntimeMode) -> &'static str {
    match runtime_mode {
        RuntimeMode::ApprovalRequired => "read-only",
        RuntimeMode::AutoAcceptEdits => "workspace-write",
        // Codex has no plan mode; the daemon refuses it for this harness.
        RuntimeMode::Plan => "read-only",
        RuntimeMode::FullAccess => "danger-full-access",
    }
}

/// Records a `model/list` result, or clears the catalogue when the fetch
/// failed.
///
/// Kept separate from the request so a test can prove the two outcomes: a
/// failure must not leave the previous model's efforts behind, because the
/// daemon would then validate the new model against a stale entry.
fn refreshed_catalog(
    catalog: &mut Option<CodexCatalog>,
    result: Option<Value>,
    requested: Option<&str>,
) {
    *catalog = result.and_then(|result| catalog_from_model_list(&result, requested));
}

/// Why `model` is not in the catalogue, when the catalogue is known.
///
/// `None` means the switch may proceed: the id is offered, it is the CLI's own
/// default alias, the catalogue is unknown, or it named no models at all.
fn unknown_codex_model(catalog: Option<&CodexCatalog>, model: &str) -> Option<String> {
    let catalog = catalog?;
    if catalog.models.is_empty()
        || model == "default"
        || catalog.models.iter().any(|id| id == model)
    {
        return None;
    }
    Some(format!(
        "model `{model}`; codex offers: {}",
        catalog.models.join(", ")
    ))
}

/// The catalogue from a `model/list` reply, for one thread's model.
///
/// `requested` is the model the thread named; without one the catalogue's
/// default entry supplies the per-model options. The full id list is always
/// kept, even when the reply has no entry for the thread's model: an installed
/// CLI can drop the model a thread was created on (`gpt-5.1-codex` is absent
/// from codex-cli 0.171.0's list), and the daemon still needs the ids to offer
/// and validate a switch. Only the per-model options — efforts, fast tier and
/// default effort — stay unknown in that case, rather than borrowing another
/// model's.
fn catalog_from_model_list(result: &Value, requested: Option<&str>) -> Option<CodexCatalog> {
    let entries = result["data"].as_array()?;
    let models = entries
        .iter()
        .filter_map(|entry| entry["id"].as_str())
        .map(str::to_string)
        .collect();
    // Every entry names its own options, so the fast answer for each listed
    // model is kept: the daemon persists them and can then answer a switch to
    // a model no live session runs.
    let fast_by_model: BTreeMap<String, bool> = entries
        .iter()
        .filter_map(|entry| {
            let id = entry["id"].as_str()?;
            Some((id.to_string(), entry_offers_fast(entry)))
        })
        .collect();
    let entry = match requested {
        Some(id) => entries
            .iter()
            .find(|entry| entry["id"].as_str() == Some(id)),
        None => entries.iter().find(|entry| entry["isDefault"] == true),
    };
    let Some(entry) = entry else {
        return Some(CodexCatalog {
            models,
            listed: false,
            efforts: Vec::new(),
            default_effort: None,
            fast: false,
            fast_by_model,
        });
    };
    let efforts = entry["supportedReasoningEfforts"]
        .as_array()
        .map(|efforts| {
            efforts
                .iter()
                .filter_map(|option| option["reasoningEffort"].as_str())
                .map(str::to_string)
                .collect()
        })
        .unwrap_or_default();
    let fast = entry_offers_fast(entry);
    let default_effort = entry["defaultReasoningEffort"].as_str().map(str::to_string);
    Some(CodexCatalog {
        models,
        listed: true,
        efforts,
        default_effort,
        fast,
        fast_by_model,
    })
}

/// Whether one `model/list` entry names a fast service tier.
fn entry_offers_fast(entry: &Value) -> bool {
    entry["serviceTiers"]
        .as_array()
        .is_some_and(|tiers| tiers.iter().any(|tier| tier["id"] == FAST_SERVICE_TIER))
        || entry["additionalSpeedTiers"]
            .as_array()
            .is_some_and(|tiers| tiers.iter().any(|tier| tier == "fast"))
}

/// Best-effort session probes should not delay the first turn for two minutes.
const MODEL_LIST_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(10);
const CONFIG_READ_TIMEOUT: std::time::Duration = std::time::Duration::from_secs(3);

/// The level a turn with no level of its own must name, if any.
///
/// Codex keeps a level named on a turn for later turns, so leaving the field
/// out is only right while the thread carries none rein named: then Codex
/// applies its own config, as the person left it. Once one was named, a turn
/// with no level restores what an untouched thread runs: the configured
/// `model_reasoning_effort` when the current model takes it (Codex falls back
/// for a model that does not), else the model's own default.
fn untouched_effort(
    overridden: bool,
    configured: Option<&str>,
    catalog: Option<&CodexCatalog>,
) -> Option<String> {
    if !overridden {
        return None;
    }
    let offered = |level: &str| {
        catalog.is_none_or(|catalog| {
            catalog.efforts.is_empty()
                || catalog
                    .efforts
                    .iter()
                    .any(|value| value.eq_ignore_ascii_case(level))
        })
    };
    configured
        .map(str::trim)
        .filter(|level| !level.is_empty() && offered(level))
        .map(str::to_owned)
        .or_else(|| catalog.and_then(|catalog| catalog.default_effort.clone()))
}

/// The `turn/start` parameters for one prompt.
///
/// Codex applies model, approval policy, sandbox, effort and service tier per
/// turn ("this turn and subsequent turns"), so a live thread switch is a field
/// change here and nothing more. `restore_effort` is the level to name when the
/// thread has none of its own (see [`untouched_effort`]).
fn turn_params(
    settings: &CodexSettings,
    restore_effort: Option<&str>,
    thread_id: String,
    input: Vec<Value>,
) -> Value {
    let mut params = json!({
        "threadId": thread_id,
        "input": input,
        "approvalPolicy": approval_policy(settings.runtime_mode),
        "sandboxPolicy": sandbox_policy(settings.runtime_mode, &settings.writable_roots),
        "serviceTierForTurn": if settings.fast {
            FAST_SERVICE_TIER
        } else {
            "default"
        },
    });
    if let Some(model) = model_argument(&settings.model) {
        params["model"] = Value::String(model.to_string());
    }
    // An unset effort is named only to undo an earlier override; omitting the
    // field would keep it.
    if let Some(effort) = settings
        .effort
        .as_deref()
        .or(restore_effort)
        .map(str::trim)
        .filter(|effort| !effort.is_empty())
    {
        params["effort"] = Value::String(effort.to_string());
    }
    params
}

/// The `turn/start` sandbox policy object for a permission mode. The
/// workspace sandbox also writes in `writable_roots`; every mode reads
/// outside the workspace already.
fn sandbox_policy(runtime_mode: RuntimeMode, writable_roots: &[PathBuf]) -> Value {
    match runtime_mode {
        RuntimeMode::ApprovalRequired | RuntimeMode::Plan => {
            json!({ "type": "readOnly", "networkAccess": false })
        }
        RuntimeMode::AutoAcceptEdits => {
            let mut policy = json!({
                "type": "workspaceWrite",
                "networkAccess": false,
            });
            if !writable_roots.is_empty() {
                policy["writableRoots"] = json!(writable_roots);
            }
            policy
        }
        RuntimeMode::FullAccess => json!({ "type": "dangerFullAccess" }),
    }
}

/// Builds the per-thread `config` object that injects the rein MCP server.
fn mcp_config(spec: &SessionSpec) -> Option<Value> {
    let endpoint = spec
        .mcp_endpoint
        .as_deref()
        .map(str::trim)
        .filter(|endpoint| !endpoint.is_empty())?;
    let token = spec
        .env_overrides
        .get(ENV_MCP_AUTH_TOKEN)
        .or_else(|| spec.env_overrides.get(ENV_MCP_BEARER_TOKEN))
        .map(String::as_str)
        .filter(|token| !token.is_empty());

    let mut server = json!({
        "url": endpoint,
        "tool_timeout_sec": MCP_TOOL_TIMEOUT_SECS,
    });
    if let Some(token) = token {
        server["http_headers"] = json!({ "Authorization": format!("Bearer {token}") });
    }
    Some(json!({ "mcp_servers.rein": server }))
}

fn model_provider(env: &BTreeMap<String, String>) -> Option<&str> {
    env.get(ENV_MODEL_PROVIDER)
        .map(|provider| provider.trim())
        .filter(|provider| !provider.is_empty())
}

/// The config that makes Codex treat the checkout at `workspace` as untrusted,
/// so its `.codex` config, hooks, rules, MCP servers and agents have no effect
/// (ADR-266).
///
/// It has to be said: Codex gives a linked worktree the trust of its
/// repository, and records the repository as trusted when a client opens a
/// thread there that may write. An entry for the folder itself wins over both.
/// Every folder up to the top of the checkout gets one, as written and as it
/// resolves, since Codex looks each of them up. `AGENTS.md` and skills are text
/// and stay, but a skill may not install the MCP servers it names.
fn untrusted_arguments(workspace: &Path) -> Vec<String> {
    let resolved = workspace.canonicalize().ok();
    let mut folders = std::collections::BTreeSet::new();
    for start in std::iter::once(workspace).chain(resolved.as_deref()) {
        let is_top = |folder: &&Path| folder.join(".git").symlink_metadata().is_ok();
        let top = start.ancestors().find(is_top).unwrap_or(start);
        for folder in start
            .ancestors()
            .take_while(|folder| folder.starts_with(top))
        {
            // Codex compares without the prefix Windows puts on a resolved path.
            let name = folder.to_string_lossy();
            folders.insert(name.strip_prefix(r"\\?\").unwrap_or(&name).to_owned());
        }
    }
    let entries: Vec<String> = folders
        .iter()
        // A JSON string is a TOML one, too.
        .map(|folder| format!("{} = {{ trust_level = \"untrusted\" }}", json!(folder)))
        .collect();
    vec![
        format!("projects={{ {} }}", entries.join(", ")),
        "features.skill_mcp_dependency_install=false".to_owned(),
    ]
}

/// Provider overrides translated into `codex -c key=value` arguments.
///
/// The provider name comes from [`ENV_MODEL_PROVIDER`]; its base URL from
/// [`ENV_BASE_URL`] or `OPENAI_BASE_URL`. When only a base URL is supplied the
/// built-in OpenAI provider is redirected with `openai_base_url`, which is the
/// shape Codex documents.
fn provider_arguments(env: &BTreeMap<String, String>) -> Vec<String> {
    let provider = model_provider(env);
    let base_url = env
        .get(ENV_BASE_URL)
        .or_else(|| env.get("OPENAI_BASE_URL"))
        .map(String::as_str)
        .map(str::trim)
        .filter(|url| !url.is_empty());
    let api_key_env = env
        .get(ENV_API_KEY_ENV)
        .map(String::as_str)
        .map(str::trim)
        .filter(|name| !name.is_empty());
    let wire_api = env
        .get(ENV_WIRE_API)
        .map(String::as_str)
        .map(str::trim)
        .filter(|api| !api.is_empty())
        .unwrap_or("responses");

    let mut arguments = Vec::new();
    match (provider, base_url) {
        (Some(provider), Some(base_url)) => {
            arguments.push(format!("model_provider={provider}"));
            arguments.push(format!("model_providers.{provider}.base_url={base_url}"));
            arguments.push(format!("model_providers.{provider}.wire_api={wire_api}"));
            arguments.push(format!(
                "model_providers.{provider}.requires_openai_auth=false"
            ));
            if let Some(api_key_env) = api_key_env {
                arguments.push(format!("model_providers.{provider}.env_key={api_key_env}"));
            }
        }
        (Some(provider), None) => arguments.push(format!("model_provider={provider}")),
        (None, Some(base_url)) => arguments.push(format!("openai_base_url={base_url}")),
        (None, None) => {}
    }
    arguments
}

/// The `turn/steer` parameters for one message.
///
/// Kept separate so the wire shape (thread, expected turn and normalized input)
/// is testable without a live app-server.
pub fn steer_params(
    thread_id: &str,
    expected_turn_id: &str,
    text: &str,
    attachments: &[AttachmentRef],
) -> Value {
    json!({
        "threadId": thread_id,
        "expectedTurnId": expected_turn_id,
        "input": build_turn_input(text, attachments),
    })
}

/// The request method and parameters that deliver one message into the
/// running turn.
///
/// The method is app-server's own name; naming the expected turn is what makes
/// a steer that loses its race a server-side rejection instead of a message
/// landing in whatever turn runs next.
pub fn steer_request(
    thread_id: &str,
    expected_turn_id: &str,
    text: &str,
    attachments: &[AttachmentRef],
) -> (&'static str, Value) {
    (
        "turn/steer",
        steer_params(thread_id, expected_turn_id, text, attachments),
    )
}

/// Builds the `turn/start` input array from text and attachments.
///
/// Images become `localImage` items (Codex reads the path itself); every other
/// attachment becomes a `mention` item, and the prompt also states the absolute
/// path so the model can refer to the file even if the mention is ignored.
pub fn build_turn_input(text: &str, attachments: &[AttachmentRef]) -> Vec<Value> {
    let mut input = Vec::new();
    let mut full_text = text.to_string();
    let mut path_lines = Vec::new();

    for attachment in attachments {
        let name = attachment
            .path
            .file_name()
            .map(|name| name.to_string_lossy().into_owned())
            .unwrap_or_else(|| attachment.id.to_string());
        let path = attachment.path.display().to_string();
        let media_type = attachments::media_type(attachment);
        let class = AttachmentClass::of(&media_type, &attachment.path);
        match attachments::strategy(HarnessKind::Codex, class) {
            // Codex reads the file itself; the path rides the item.
            AttachmentDelivery::LocalImagePath => {
                input.push(json!({ "type": "localImage", "path": path }));
            }
            // Everything else becomes an @path mention.
            _ => {
                input.push(json!({
                    "type": "mention",
                    "name": name,
                    "path": path,
                }));
            }
        }
        path_lines.push(attachments::path_line(attachment));
    }

    if !path_lines.is_empty() {
        if !full_text.is_empty() {
            full_text.push('\n');
        }
        full_text.push_str(&path_lines.join("\n"));
    }
    if !full_text.is_empty() {
        input.insert(0, json!({ "type": "text", "text": full_text }));
    }
    input
}

/// Detects a `codex` installation on this host.
///
/// Search order: every `PATH` entry, then where Codex's own installer puts it
/// (`~/.local/bin`, `%LOCALAPPDATA%\Programs\OpenAI\Codex\bin` on Windows), then
/// the common per-user install locations (`~/.bun/bin`, `~/.npm-global/bin`,
/// and on Windows `%APPDATA%\npm`). The first candidate that answers `codex --version` wins.
pub fn detect_codex() -> Option<HarnessInstall> {
    detect_codex_install().install()
}

/// Like [`detect_codex`], telling a CLI that did not answer `--version` in time
/// from one that is not there.
pub fn detect_codex_install() -> crate::Detection {
    probe_codex_install(crate::versions::VERSION_TIMEOUT).detection
}

/// Like [`detect_codex_install`] with `timeout` per candidate, also naming the candidates
/// that timed out. A session start uses it with its longer budget.
pub fn probe_codex_install(timeout: std::time::Duration) -> crate::versions::Probed {
    let candidates = candidate_dirs().into_iter().flat_map(|directory| {
        candidate_names()
            .into_iter()
            .map(move |name| directory.join(name))
    });
    crate::versions::probe_first(candidates, |path| probe_version(path, timeout))
}

fn candidate_dirs() -> Vec<PathBuf> {
    crate::versions::install_search_dirs(
        HarnessKind::Codex,
        &[".local/bin", ".bun/bin", ".npm-global/bin", "bin"],
    )
}

fn candidate_names() -> Vec<&'static str> {
    if cfg!(windows) {
        vec!["codex.exe", "codex.cmd", "codex.bat", "codex"]
    } else {
        vec!["codex"]
    }
}

fn probe_version(
    path: &Path,
    timeout: std::time::Duration,
) -> Result<Option<String>, crate::versions::VersionError> {
    version_from(cli_command(path), timeout)
}

/// The version `command` reports when asked with `--version`.
fn version_from(
    mut command: std::process::Command,
    timeout: std::time::Duration,
) -> Result<Option<String>, crate::versions::VersionError> {
    command.arg("--version");
    let output = crate::versions::run_version(command, timeout)?;
    if !output.status.success() {
        return Ok(None);
    }
    let stdout = String::from_utf8_lossy(&output.stdout);
    Ok(parse_version(&stdout).or_else(|| parse_version(&String::from_utf8_lossy(&output.stderr))))
}

fn cli_command(path: &Path) -> std::process::Command {
    #[cfg(windows)]
    {
        let extension = path
            .extension()
            .and_then(|extension| extension.to_str())
            .map(str::to_ascii_lowercase);
        if matches!(extension.as_deref(), Some("cmd" | "bat")) {
            let mut command = std::process::Command::new("cmd");
            command.arg("/C").arg(path);
            return command;
        }
    }
    std::process::Command::new(path)
}

fn parse_version(text: &str) -> Option<String> {
    let line = text.lines().find(|line| !line.trim().is_empty())?.trim();
    for token in line.split_whitespace() {
        let token = token.trim_start_matches('v');
        if !token.starts_with(|character: char| character.is_ascii_digit()) {
            continue;
        }
        let version: String = token
            .chars()
            .take_while(|character| {
                character.is_ascii_digit() || *character == '.' || *character == '-'
            })
            .collect();
        let version = version.trim_end_matches(['.', '-']);
        if !version.is_empty() {
            return Some(version.to_string());
        }
    }
    None
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use rein_protocol::AttachmentId;

    #[test]
    fn a_finished_turn_forgets_its_unanswered_approvals() {
        let approvals: Approvals = Arc::new(Mutex::new(HashMap::new()));
        lock(&approvals).insert(
            "approval_1".into(),
            PendingApproval {
                rpc_id: json!(7),
                method: "item/commandExecution/requestApproval".into(),
                params: Value::Null,
            },
        );
        forget_finished_turn_approvals(
            &approvals,
            &[HarnessEvent::TextDelta {
                text: "still working".into(),
            }],
        );
        assert_eq!(lock(&approvals).len(), 1, "a running turn keeps it");
        forget_finished_turn_approvals(
            &approvals,
            &[HarnessEvent::TurnCompleted {
                status: TurnStatus::Interrupted,
                usage: rein_protocol::Usage::default(),
            }],
        );
        assert!(lock(&approvals).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn a_slow_catalogue_is_optional_and_releases_the_pending_entry() {
        let mut session = closed_session();
        let (tx, _rx) = mpsc::channel(1);
        session.stdin_tx = Some(tx);
        let start = tokio::time::Instant::now();
        session.refresh_catalog().await;
        assert!(start.elapsed() <= std::time::Duration::from_secs(11));
        assert!(!session.is_closed());
        assert!(lock(&session.transport.pending).is_empty());
    }

    #[tokio::test(start_paused = true)]
    async fn critical_startup_timeouts_are_terminal() {
        for method in [
            "initialize",
            "thread/start",
            "thread/resume",
            "thread/fork",
            "thread/revert",
        ] {
            let mut session = closed_session();
            let (tx, _rx) = mpsc::channel(1);
            session.stdin_tx = Some(tx);
            assert!(matches!(
                session.request(method, json!({})).await,
                Err(HarnessError::Transport { .. })
            ));
            assert!(session.is_closed(), "{method}");
            assert!(matches!(
                session.request(method, json!({})).await,
                Err(HarnessError::NotSent { .. })
            ));
        }
    }
    /// A session whose writer channel is already gone.
    fn closed_session() -> CodexSession {
        CodexSession {
            kind: HarnessKind::Codex,
            stdin_tx: None,
            events_rx: None,
            delivery: None,
            supervisor: None,
            pid: 0,
            shutting_down: Arc::new(AtomicBool::new(false)),
            interrupt_requested: Arc::new(AtomicBool::new(false)),
            shared: Arc::new(Mutex::new({
                let mut shared = SharedState::new();
                // A live session id and turn so the steer reaches the write.
                shared.session_id = Some("thread_test".into());
                shared.turn_id = Some("turn_test".into());
                shared
            })),
            transport: Transport::default(),
            approvals: Arc::new(Mutex::new(HashMap::new())),
            next_id: Arc::new(AtomicU64::new(1)),
            raised: mpsc::channel(1).0,
            first_attachments: Vec::new(),
            first_send: false,
            closed: false,
            channel: None,
            settings: CodexSettings {
                model: "test".into(),
                runtime_mode: RuntimeMode::ApprovalRequired,
                effort: None,
                fast: false,
                writable_roots: Vec::new(),
            },
            catalog: None,
            configured_effort: None,
            effort_overridden: false,
        }
    }

    #[tokio::test]
    async fn native_secret_questions_use_private_files_without_an_mcp_tool() {
        #[derive(Debug)]
        struct Cards;
        #[async_trait]
        impl crate::PrivateQuestions for Cards {
            async fn ask(
                &self,
                fields: Vec<rein_protocol::SecretRequestField>,
                _: tokio::sync::watch::Receiver<()>,
            ) -> Option<Vec<String>> {
                assert_eq!(fields[0].label, "Account?");
                assert!(!fields[0].secret);
                assert_eq!(fields[0].placeholder.as_deref(), Some("A, B"));
                assert_eq!(fields[1].label, "PIN?");
                assert!(fields[1].secret);
                assert!(fields[1].placeholder.is_none());
                Some(vec!["file-one".into(), "file-two".into()])
            }
        }
        let (_cancel, cancelled) = tokio::sync::watch::channel(());
        let params = json!({"questions":[
            {"id":"account","question":"Account?","options":[{"label":"A"},{"label":"B"}]},
            {"id":"pin","question":"PIN?","isSecret":true}
        ]});
        let mut state = SharedState::new();
        state.session_id = Some("root".into());
        state.turn_id = Some("active".into());
        state.private_questions = Some(Arc::new(Cards));
        for wrong in [
            json!({"threadId":"child","turnId":"active"}),
            json!({"threadId":"root","turnId":"old"}),
            json!({"threadId":"root"}),
            json!({"turnId":"active"}),
        ] {
            assert!(state.private_card(&wrong).is_none());
        }
        let cards = state
            .private_card(&json!({"threadId":"root","turnId":"active"}))
            .unwrap();
        let reply = private_response(cards, &json!(42), &params, cancelled).await;
        assert_eq!(reply["id"], 42);
        for (id, path) in [("account", "file-one"), ("pin", "file-two")] {
            assert!(
                reply["result"]["answers"][id]["answers"][0]
                    .as_str()
                    .unwrap()
                    .contains(path)
            );
        }
    }

    #[tokio::test]
    async fn a_closed_writer_is_a_definite_pre_write_failure() {
        let mut session = closed_session();
        let error = session
            .steer(UserInput {
                text: "go left".into(),
                attachments: Vec::new(),
            })
            .await
            .expect_err("a closed writer cannot take the steer");
        assert!(
            matches!(error, HarnessError::NotSent { .. }),
            "a frame the writer never accepted is not an uncertain transport failure: {error:?}"
        );
    }

    #[test]
    fn parses_the_codex_version_banner() {
        assert_eq!(
            parse_version("codex-cli 0.168.0").as_deref(),
            Some("0.168.0")
        );
        assert_eq!(parse_version("v1.2.3\n").as_deref(), Some("1.2.3"));
        assert_eq!(parse_version("\n\n"), None);
    }

    #[cfg(unix)]
    #[test]
    fn probes_an_executable_and_reads_its_version() {
        let directory = tempfile::tempdir().expect("tempdir");
        let path = directory.path().join("codex");
        crate::test_scripts::write_script(&path, "#!/bin/sh\necho 'codex-cli 0.168.0'\n");
        assert_eq!(
            probe_version(&path, crate::versions::VERSION_TIMEOUT),
            Ok(Some("0.168.0".to_owned()))
        );
    }

    #[test]
    fn runtime_modes_map_to_codex_policy_and_sandbox() {
        assert_eq!(approval_policy(RuntimeMode::ApprovalRequired), "untrusted");
        assert_eq!(sandbox_mode(RuntimeMode::ApprovalRequired), "read-only");
        assert_eq!(approval_policy(RuntimeMode::AutoAcceptEdits), "on-request");
        assert_eq!(
            sandbox_mode(RuntimeMode::AutoAcceptEdits),
            "workspace-write"
        );
        assert_eq!(approval_policy(RuntimeMode::FullAccess), "never");
        assert_eq!(sandbox_mode(RuntimeMode::FullAccess), "danger-full-access");
    }

    #[test]
    fn mcp_config_uses_the_dotted_thread_key() {
        let mut spec = crate::test_spec();
        spec.mcp_endpoint = Some("https://hub.example/mcp".into());
        spec.env_overrides
            .insert(ENV_MCP_AUTH_TOKEN.into(), "secret".into());
        let config = mcp_config(&spec).expect("config");
        assert_eq!(config["mcp_servers.rein"]["url"], "https://hub.example/mcp");
        assert_eq!(
            config["mcp_servers.rein"]["http_headers"]["Authorization"],
            "Bearer secret"
        );
        assert_eq!(
            config["mcp_servers.rein"]["tool_timeout_sec"],
            MCP_TOOL_TIMEOUT_SECS
        );
    }

    #[test]
    fn provider_overrides_become_codex_config_arguments() {
        let mut env = BTreeMap::new();
        env.insert(ENV_MODEL_PROVIDER.into(), "cliproxyapi".into());
        env.insert(ENV_BASE_URL.into(), "http://127.0.0.1:8317/v1".into());
        let arguments = provider_arguments(&env);
        assert!(arguments.contains(&"model_provider=cliproxyapi".to_string()));
        assert!(arguments.contains(
            &"model_providers.cliproxyapi.base_url=http://127.0.0.1:8317/v1".to_string()
        ));
        assert!(
            arguments
                .contains(&"model_providers.cliproxyapi.requires_openai_auth=false".to_string())
        );
    }

    #[test]
    fn a_named_key_env_and_wire_api_are_passed_to_codex() {
        let mut env = BTreeMap::new();
        env.insert(ENV_MODEL_PROVIDER.into(), "rein-proxy_0".into());
        env.insert(ENV_BASE_URL.into(), "https://proxy.example/v1".into());
        env.insert(ENV_API_KEY_ENV.into(), "CLIPROXY_API_KEY".into());
        env.insert(ENV_WIRE_API.into(), "responses".into());
        let arguments = provider_arguments(&env);
        assert!(
            arguments
                .contains(&"model_providers.rein-proxy_0.env_key=CLIPROXY_API_KEY".to_string())
        );
        assert!(arguments.contains(&"model_providers.rein-proxy_0.wire_api=responses".to_string()));
        // The key itself stays in the child environment, never in argv.
        assert!(!arguments.iter().any(|argument| argument.contains("sk-")));
    }

    #[test]
    fn openai_base_url_redirects_the_builtin_provider() {
        let mut env = BTreeMap::new();
        env.insert("OPENAI_BASE_URL".into(), "http://127.0.0.1:8317/v1".into());
        assert_eq!(
            provider_arguments(&env),
            vec!["openai_base_url=http://127.0.0.1:8317/v1".to_string()]
        );
    }

    #[test]
    fn turn_input_uses_text_images_and_mentions() {
        let image = AttachmentRef {
            id: AttachmentId::from_content(b"png"),
            path: PathBuf::from("/tmp/shot.png"),
            media_type: "image/png".into(),
        };
        let file = AttachmentRef {
            id: AttachmentId::from_content(b"csv"),
            path: PathBuf::from("/tmp/report.csv"),
            media_type: "text/csv".into(),
        };
        let input = build_turn_input("look", &[image, file]);
        assert_eq!(input[0]["type"], "text");
        assert!(
            input[0]["text"]
                .as_str()
                .is_some_and(|text| text.contains("[Attached image \"shot.png\""))
        );
        assert_eq!(input[1]["type"], "localImage");
        assert_eq!(input[1]["path"], "/tmp/shot.png");
        assert_eq!(input[2]["type"], "mention");
        assert_eq!(input[2]["name"], "report.csv");
        assert_eq!(input[2]["path"], "/tmp/report.csv");
    }

    #[test]
    fn a_native_fork_opens_the_thread_with_thread_fork() {
        let mut spec = crate::test_spec();
        spec.resume_id = Some("thread-source".into());
        spec.native_fork = true;
        assert_eq!(
            thread_open_method(&spec),
            ("thread/fork", true),
            "a fork names the source thread"
        );

        spec.native_fork = false;
        assert_eq!(thread_open_method(&spec), ("thread/resume", true));

        spec.resume_id = None;
        spec.native_fork = true;
        assert_eq!(
            thread_open_method(&spec),
            ("thread/start", false),
            "a fresh thread has nothing to fork"
        );
    }

    #[test]
    fn a_fork_request_stops_at_the_chosen_provider_turn() {
        let mut spec = crate::test_spec();
        spec.resume_id = Some("thread-source".into());
        spec.native_fork = true;
        spec.native_fork_turn = Some("turn-provider-2".into());
        let (method, _) = thread_open_method(&spec);
        let mut params = json!({});
        bound_thread_open(&spec, method, &mut params);
        assert_eq!(
            params["lastTurnId"], "turn-provider-2",
            "the fork names the provider turn it copies through: {params}"
        );

        // A resume has no bound, and a fork without a named turn sends none.
        let mut resume = json!({});
        bound_thread_open(&spec, "thread/resume", &mut resume);
        assert!(resume.get("lastTurnId").is_none());

        spec.native_fork_turn = None;
        let mut unbounded = json!({});
        bound_thread_open(&spec, "thread/fork", &mut unbounded);
        assert!(unbounded.get("lastTurnId").is_none());
    }

    /// The real startup sends `thread/fork` with the chosen provider turn, not
    /// only the helper that builds it: a fake app-server logs every frame.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_fork_start_names_the_turn_to_copy_through() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let log = workspace.path().join("frames.log");
        let path = workspace.path().join("codex");
        let script = format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s
' "$line" >> "{log}"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{}}}}\n' "$id" ;;
    *'"method":"thread/fork"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"thread":{{"id":"thread-forked","model":"gpt-6.1"}}}}}}\n' "$id" ;;
    *'"method":"model/list"'*)
      printf '{{"jsonrpc":"2.0","id":%s,"result":{{"data":[]}}}}\n' "$id" ;;
  esac
done
"#,
            log = log.display()
        );
        crate::test_scripts::write_script(&path, &script);
        let harness = CodexHarness::with_install(HarnessInstall {
            path,
            version: "0.0.0-fake".into(),
        });
        let mut spec = crate::test_spec();
        spec.workspace = workspace.path().to_path_buf();
        spec.model = "gpt-6.1".into();
        spec.resume_id = Some("thread-source".into());
        spec.native_fork = true;
        spec.native_fork_turn = Some("turn-provider-2".into());
        spec.mcp_endpoint = None;
        let session = harness.start_session(spec).await.expect("start the fork");

        let frames: Vec<serde_json::Value> = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        assert_eq!(frames[0]["method"], "initialize");
        assert_eq!(frames[1], json!({"method":"initialized"}));
        assert_eq!(frames[2]["method"], "thread/fork");
        let fork = frames
            .iter()
            .find(|frame| frame["method"] == "thread/fork")
            .expect("the fork request reached the app-server");
        assert_eq!(
            fork["params"]["config"]["mcp_optional_startup_grace_ms"],
            10_000
        );
        assert_eq!(fork["params"]["threadId"], "thread-source");
        assert_eq!(
            fork["params"]["lastTurnId"], "turn-provider-2",
            "the request names the provider turn to copy through: {fork}"
        );
        let mut session = session;
        let _ = session.shutdown().await;
    }

    /// Starts a resume of `thread-x` against a fake app-server that answers
    /// `thread/resume` through `resume` (a shell `case` body) and logs every
    /// frame.
    #[cfg(unix)]
    async fn resume_against(resume: &str) -> (Result<(), HarnessError>, Vec<serde_json::Value>) {
        let workspace = tempfile::tempdir().expect("tempdir");
        let log = workspace.path().join("frames.log");
        let state = workspace.path().join("unarchived");
        let path = workspace.path().join("codex");
        let script = format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s
' "$line" >> "{log}"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"id":%s,"result":{{}}}}\n' "$id" ;;
    *'"method":"thread/unarchive"'*)
      touch "{state}"
      printf '{{"id":%s,"result":{{}}}}\n' "$id" ;;
    *'"method":"thread/resume"'*)
      {resume} ;;
    *'"method":"model/list"'*)
      printf '{{"id":%s,"result":{{"data":[]}}}}\n' "$id" ;;
    *'"method":"config/read"'*)
      printf '{{"id":%s,"result":{{"config":{{}}}}}}\n' "$id" ;;
  esac
done
"#,
            log = log.display(),
            state = state.display(),
        );
        crate::test_scripts::write_script(&path, &script);
        let harness = CodexHarness::with_install(HarnessInstall {
            path,
            version: "0.0.0-fake".into(),
        });
        let mut spec = crate::test_spec();
        spec.workspace = workspace.path().to_path_buf();
        spec.model = "gpt-6.1".into();
        spec.resume_id = Some("thread-x".into());
        spec.mcp_endpoint = None;
        let result = match harness.start_session(spec).await {
            Ok(mut session) => {
                let _ = session.shutdown().await;
                Ok(())
            }
            Err(error) => Err(error),
        };
        let frames = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        (result, frames)
    }

    /// A thread whose rollout is gone can never be resumed: the daemon gets
    /// the typed signal and continues on a fresh thread (ADR-200).
    #[cfg(unix)]
    #[tokio::test]
    async fn a_missing_rollout_means_the_conversation_is_gone() {
        let (result, _) = resume_against(
            r#"printf '{"id":%s,"error":{"code":-32600,"message":"no rollout found for thread id thread-x"}}\n' "$id""#,
        )
        .await;
        match result {
            Err(HarnessError::ResumeGone { message, .. }) => {
                assert!(message.contains("no rollout found"), "{message}")
            }
            other => panic!("expected ResumeGone, got {other:?}"),
        }
    }

    /// An archived thread is unarchived once and resumed with its history.
    #[cfg(unix)]
    #[tokio::test]
    async fn an_archived_thread_is_unarchived_and_resumed() {
        let (result, frames) = resume_against(
            r#"if [ -e "$(dirname "$0")/unarchived" ]; then
        printf '{"id":%s,"result":{"thread":{"id":"thread-x","model":"gpt-6.1"}}}\n' "$id"
      else
        printf '{"id":%s,"error":{"code":-32600,"message":"session thread-x is archived. Run `codex unarchive thread-x` first."}}\n' "$id"
      fi"#,
        )
        .await;
        result.expect("the unarchived thread resumes");
        let methods: Vec<&str> = frames
            .iter()
            .filter_map(|frame| frame["method"].as_str())
            .filter(|method| method.starts_with("thread/"))
            .collect();
        assert_eq!(
            methods,
            ["thread/resume", "thread/unarchive", "thread/resume"],
            "{frames:?}"
        );
        let unarchive = frames
            .iter()
            .find(|frame| frame["method"] == "thread/unarchive")
            .expect("unarchive sent");
        assert_eq!(unarchive["params"]["threadId"], "thread-x");
    }

    /// Any other refusal keeps the stored thread, and is not retried.
    #[cfg(unix)]
    #[tokio::test]
    async fn another_resume_failure_keeps_the_conversation() {
        let (result, frames) = resume_against(
            r#"printf '{"id":%s,"error":{"code":-32600,"message":"model gpt-6.1 not found"}}\n' "$id""#,
        )
        .await;
        assert!(
            matches!(result, Err(HarnessError::Protocol { .. })),
            "{result:?}"
        );
        assert!(
            !frames
                .iter()
                .any(|frame| frame["method"] == "thread/unarchive"),
            "{frames:?}"
        );
    }

    #[test]
    fn only_codex_s_exact_answers_are_recognised() {
        assert!(rollout_is_gone(
            "codex thread/resume failed: no rollout found for thread id 019a"
        ));
        assert!(!rollout_is_gone(
            "codex thread/resume failed: model not found"
        ));
        assert!(thread_is_archived("session 019a is archived."));
        assert!(thread_is_archived(
            "run `codex unarchive 019a` to restore it"
        ));
        assert!(!thread_is_archived("the session archive is busy"));
        assert!(!thread_is_archived(
            "session 019a is not archived yet? no: is active"
        ));
    }

    /// A stranger's code (ADR-266): the checkout is untrusted on a first start,
    /// a resume and a fork, whatever its repository is.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_strangers_project_is_untrusted() {
        let dir = tempfile::tempdir().expect("tempdir");
        let log = dir.path().join("argv");
        let program = dir.path().join("codex");
        let script = format!("#!/bin/sh\nprintf '%s\\n' \"$@\" > '{}'\n", log.display());
        crate::test_scripts::write_script(&program, &script);
        let checkout = dir.path().join("a \"b\" checkout");
        let workspace = checkout.join("app");
        std::fs::create_dir_all(&workspace).expect("workspace");
        std::fs::write(checkout.join(".git"), "gitdir: /elsewhere\n").expect("gitfile");
        let argv = async |foreign: bool, resume: Option<&str>, fork: bool| {
            let harness = CodexHarness::with_install(HarnessInstall {
                path: program.clone(),
                version: "0.180.0".into(),
            });
            let mut spec = crate::test_spec();
            spec.workspace = workspace.clone();
            spec.foreign = foreign;
            spec.resume_id = resume.map(str::to_owned);
            spec.native_fork = fork;
            assert!(harness.start_session(spec).await.is_err(), "it only logs");
            let argv = std::fs::read_to_string(&log).expect("argv");
            argv.lines().map(str::to_owned).collect::<Vec<_>>()
        };
        for (resume, fork) in [(None, false), (Some("t1"), false), (Some("t1"), true)] {
            let own = argv(false, resume, fork).await;
            assert_eq!(own, ["app-server", "-c", "thread_unload_delay_secs=0"]);
            let held = argv(true, resume, fork).await;
            assert_eq!(held[..3], own[..]);
            assert_eq!(held[3], "-c");
            let untrusted = r#" = { trust_level = "untrusted" }"#;
            for folder in [&checkout, &workspace] {
                let entry = format!("{}{untrusted}", json!(folder.to_string_lossy()));
                assert!(held[4].contains(&entry), "{} in {}", entry, held[4]);
            }
            assert!(held[4].starts_with("projects={ ") && held[4].ends_with(" }"));
            let above = json!(dir.path().to_string_lossy()).to_string();
            assert!(
                !held[4].contains(&format!("{above}{untrusted}")),
                "only the checkout"
            );
            assert_eq!(
                held[5..],
                ["-c", "features.skill_mcp_dependency_install=false"]
            );
        }
    }

    /// Runs one turn against a fake app-server of `version` that samples
    /// `sample` and answers whether a suggestion arrived, with every frame
    /// the fake received.
    #[cfg(unix)]
    async fn turn_with_sampler(
        version: &str,
        gate: Option<crate::PromptSuggestions>,
    ) -> (Vec<String>, Vec<serde_json::Value>) {
        let workspace = tempfile::tempdir().expect("tempdir");
        let log = workspace.path().join("frames.log");
        let path = workspace.path().join("codex");
        let script = format!(
            r#"#!/bin/sh
while IFS= read -r line; do
  printf '%s
' "$line" >> "{log}"
  id=$(printf '%s' "$line" | sed -n 's/.*"id":\([0-9][0-9]*\).*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{{"id":%s,"result":{{}}}}\n' "$id" ;;
    *'"method":"thread/start"'*)
      printf '{{"id":%s,"result":{{"thread":{{"id":"thread-1","model":"gpt-6.1"}}}}}}\n' "$id" ;;
    *'"method":"model/list"'*)
      printf '{{"id":%s,"result":{{"data":[]}}}}\n' "$id" ;;
    *'"method":"turn/start"'*)
      printf '{{"id":%s,"result":{{"turn":{{"id":"turn-1"}}}}}}\n' "$id"
      printf '{{"method":"turn/started","params":{{"threadId":"thread-1","turn":{{"id":"turn-1"}}}}}}\n'
      printf '{{"method":"turn/completed","params":{{"threadId":"thread-1","turn":{{"id":"turn-1","status":"completed"}}}}}}\n' ;;
    *'"method":"thread/sample"'*)
      sid=$(printf '%s' "$line" | sed -n 's/.*"id":"\([^"]*\)".*/\1/p')
      printf '{{"id":"%s","result":{{"responseId":"r","sourceTurnId":"turn-1","text":"  now run the tests "}}}}\n' "$sid" ;;
  esac
done
"#,
            log = log.display()
        );
        crate::test_scripts::write_script(&path, &script);
        let harness = CodexHarness::with_install(HarnessInstall {
            path,
            version: version.into(),
        });
        let mut spec = crate::test_spec();
        spec.workspace = workspace.path().to_path_buf();
        spec.model = "gpt-6.1".into();
        spec.mcp_endpoint = None;
        spec.prompt_suggestions = gate;
        let mut session = harness.start_session(spec).await.expect("start");
        let mut events = session.events();
        session
            .send(UserInput {
                text: "hi".into(),
                attachments: Vec::new(),
            })
            .await
            .expect("send");
        let mut suggestions = Vec::new();
        let mut completed = false;
        // After the turn completes, give a sample one bounded window.
        loop {
            let wait = if completed {
                std::time::Duration::from_millis(1_500)
            } else {
                std::time::Duration::from_secs(10)
            };
            match tokio::time::timeout(wait, events.next()).await {
                Ok(Some(HarnessEvent::TurnCompleted { .. })) => completed = true,
                Ok(Some(HarnessEvent::PromptSuggestion { text, turn_id })) => {
                    // The sampled turn travels with the reply (ADR-143).
                    assert_eq!(turn_id.as_deref(), Some("turn-1"));
                    suggestions.push(text);
                    break;
                }
                Ok(Some(_)) => {}
                Ok(None) | Err(_) => break,
            }
        }
        assert!(completed, "the fake turn completed");
        tokio::time::timeout(std::time::Duration::from_millis(250), session.interrupt())
            .await
            .expect("a late Stop has no target")
            .unwrap();
        let frames = std::fs::read_to_string(&log)
            .unwrap_or_default()
            .lines()
            .filter_map(|line| serde_json::from_str(line).ok())
            .collect();
        let _ = session.shutdown().await;
        (suggestions, frames)
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_completed_turn_samples_the_next_prompt_from_codex() {
        let (suggestions, frames) =
            turn_with_sampler("0.177.3", Some(crate::PromptSuggestions::always())).await;
        assert_eq!(suggestions, vec!["now run the tests".to_string()]);
        let init = frames
            .iter()
            .find(|frame| frame["method"] == "initialize")
            .expect("initialize");
        assert_eq!(init["params"]["capabilities"]["experimentalApi"], true);
        let sample = frames
            .iter()
            .find(|frame| frame["method"] == "thread/sample")
            .expect("the sample reached the app-server");
        assert_eq!(sample["params"]["threadId"], "thread-1");
        assert_eq!(sample["params"]["expectedTurnId"], "turn-1");
        assert_eq!(sample["params"]["effort"], "low");
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_closed_gate_or_an_old_codex_samples_nothing() {
        let (suggestions, frames) =
            turn_with_sampler("0.177.3", Some(crate::PromptSuggestions::never())).await;
        assert!(suggestions.is_empty());
        assert!(
            !frames
                .iter()
                .any(|frame| frame["method"] == "thread/sample")
        );

        let (suggestions, frames) =
            turn_with_sampler("0.164.0", Some(crate::PromptSuggestions::always())).await;
        assert!(suggestions.is_empty());
        assert!(
            !frames
                .iter()
                .any(|frame| frame["method"] == "thread/sample")
        );
        let init = frames
            .iter()
            .find(|frame| frame["method"] == "initialize")
            .expect("initialize");
        assert!(
            init["params"].get("capabilities").is_none(),
            "an old app-server is never asked for its experimental API: {init}"
        );
    }

    #[test]
    fn only_a_completed_root_turn_is_sampled() {
        let completed = |thread: &str, status: &str| {
            json!({
                "method": "turn/completed",
                "params": { "threadId": thread, "turn": { "id": "t1", "status": status } }
            })
        };
        assert_eq!(
            completed_root_turn(&completed("root", "completed"), Some("root")),
            Some(("root".into(), "t1".into()))
        );
        assert_eq!(
            completed_root_turn(&completed("child", "completed"), Some("root")),
            None
        );
        assert_eq!(
            completed_root_turn(&completed("root", "interrupted"), Some("root")),
            None
        );
        assert_eq!(
            completed_root_turn(&completed("root", "failed"), Some("root")),
            None
        );
        assert_eq!(
            completed_root_turn(&json!({"method": "turn/started"}), Some("root")),
            None
        );
    }

    #[test]
    fn steer_parameters_name_the_expected_turn_and_normalized_input() {
        let params = steer_params("thread_native", "turn_running", "turn left", &[]);
        assert_eq!(params["threadId"], "thread_native");
        assert_eq!(params["expectedTurnId"], "turn_running");
        assert_eq!(params["input"][0]["type"], "text");
        assert_eq!(params["input"][0]["text"], "turn left");
    }

    #[test]
    fn a_steer_is_the_app_servers_own_turn_steer_method() {
        let (method, _) = steer_request("thread_native", "turn_running", "turn left", &[]);
        assert_eq!(method, "turn/steer");
    }

    #[test]
    fn model_argument_skips_the_default_slug() {
        assert_eq!(model_argument("default"), None);
        assert_eq!(model_argument("  "), None);
        assert_eq!(model_argument("gpt-6.1-sol"), Some("gpt-6.1-sol"));
    }

    #[test]
    fn a_turn_carries_the_threads_model_effort_and_fast_tier() {
        let settings = CodexSettings {
            model: "gpt-6.2-sol".into(),
            runtime_mode: RuntimeMode::FullAccess,
            effort: Some("xhigh".into()),
            fast: true,
            writable_roots: Vec::new(),
        };
        let params = turn_params(&settings, None, "thread-1".into(), vec![]);
        assert_eq!(params["model"], "gpt-6.2-sol");
        assert_eq!(params["effort"], "xhigh");
        assert_eq!(params["serviceTierForTurn"], "priority");
        assert_eq!(params["approvalPolicy"], "never");
        assert_eq!(params["sandboxPolicy"]["type"], "dangerFullAccess");
    }

    #[test]
    fn a_projects_other_folders_are_writable_only_in_the_workspace_sandbox() {
        let roots = [PathBuf::from("/work/web")];
        let edits = sandbox_policy(RuntimeMode::AutoAcceptEdits, &roots);
        assert_eq!(edits["writableRoots"], json!(["/work/web"]));
        let alone = sandbox_policy(RuntimeMode::AutoAcceptEdits, &[]);
        assert!(alone.get("writableRoots").is_none());
        let asks = sandbox_policy(RuntimeMode::ApprovalRequired, &roots);
        assert_eq!(asks, json!({ "type": "readOnly", "networkAccess": false }));
    }

    #[test]
    fn a_turn_without_effort_or_fast_omits_them() {
        let settings = CodexSettings {
            model: "default".into(),
            runtime_mode: RuntimeMode::ApprovalRequired,
            effort: None,
            fast: false,
            writable_roots: Vec::new(),
        };
        let params = turn_params(&settings, None, "thread-1".into(), vec![]);
        assert!(params.get("model").is_none());
        assert!(params.get("effort").is_none());
        assert_eq!(params["serviceTierForTurn"], "default");
        assert_eq!(params["sandboxPolicy"]["type"], "readOnly");

        // A level to restore (after an earlier override) is named explicitly:
        // omitting the field would keep the previous turn's effort.
        let params = turn_params(&settings, Some("medium"), "thread-1".into(), vec![]);
        assert_eq!(params["effort"], "medium");
    }

    fn catalog_with(efforts: &[&str], default_effort: Option<&str>) -> CodexCatalog {
        CodexCatalog {
            models: vec!["test".into()],
            listed: true,
            efforts: efforts.iter().map(|level| (*level).into()).collect(),
            default_effort: default_effort.map(str::to_owned),
            fast: false,
            fast_by_model: BTreeMap::new(),
        }
    }

    #[test]
    fn an_untouched_level_is_left_to_codex_until_one_was_named() {
        let catalog = catalog_with(&["low", "high"], Some("low"));
        // Never overridden: nothing is named, so config.toml applies.
        assert_eq!(untouched_effort(false, Some("high"), Some(&catalog)), None);
        // After an override: back to the configured level, else the model's.
        assert_eq!(
            untouched_effort(true, Some("high"), Some(&catalog)).as_deref(),
            Some("high")
        );
        assert_eq!(
            untouched_effort(true, None, Some(&catalog)).as_deref(),
            Some("low")
        );
        assert_eq!(untouched_effort(true, None, None), None);
    }

    #[test]
    fn a_restored_level_is_one_the_current_model_takes() {
        // config.toml says `xhigh`, which this model does not offer: Codex
        // falls back to the model's own default, so that is restored.
        let catalog = catalog_with(&["low", "medium"], Some("medium"));
        assert_eq!(
            untouched_effort(true, Some("xhigh"), Some(&catalog)).as_deref(),
            Some("medium")
        );
        // Matched case-insensitively, in the model's spelling or not.
        assert_eq!(
            untouched_effort(true, Some("LOW"), Some(&catalog)).as_deref(),
            Some("LOW")
        );
        // A model whose levels are unknown keeps the configured one.
        let unknown = catalog_with(&[], None);
        assert_eq!(
            untouched_effort(true, Some("xhigh"), Some(&unknown)).as_deref(),
            Some("xhigh")
        );
    }

    /// A live session whose writes go to a scripted app-server that answers
    /// every request with `{}` and reports each `turn/start`'s params.
    fn scripted_session() -> (CodexSession, mpsc::UnboundedReceiver<Value>) {
        let (stdin_tx, mut stdin_rx) = mpsc::channel::<Vec<u8>>(16);
        let (turns_tx, turns_rx) = mpsc::unbounded_channel();
        let mut session = closed_session();
        session.stdin_tx = Some(stdin_tx);
        session.shared = Arc::new(Mutex::new({
            let mut shared = SharedState::new();
            shared.session_id = Some("thread_test".into());
            shared
        }));
        let pending = session.transport.pending.clone();
        tokio::spawn(async move {
            while let Some(bytes) = stdin_rx.recv().await {
                let frame: Value = serde_json::from_slice(&bytes).expect("a JSON frame");
                if frame["method"] == "turn/start" {
                    let _ = turns_tx.send(frame["params"].clone());
                }
                if let Some(sender) = lock(&pending).remove(&id_key(&frame["id"])) {
                    let _ = sender.send(Ok(json!({})));
                }
            }
        });
        (session, turns_rx)
    }

    /// Compact now (ADR-245, VT-7): a `/compact` prompt becomes
    /// `thread/compact/start {threadId}`, never a turn carrying the text.
    #[tokio::test]
    async fn a_compact_prompt_asks_codex_to_compact_the_thread() {
        let mut session = closed_session();
        let (tx, mut rx) = mpsc::channel(1);
        session.stdin_tx = Some(tx);
        lock(&session.shared).session_id = Some("thread_compact".into());
        let pending = session.transport.pending.clone();
        let reply = async move {
            let frame: Value = serde_json::from_slice(&rx.recv().await.unwrap()).unwrap();
            assert_eq!(frame["method"], "thread/compact/start");
            assert_eq!(frame["params"], json!({"threadId":"thread_compact"}));
            resolve_response(&pending, &json!({"id":frame["id"],"result":{}}));
        };
        let input = UserInput {
            text: "/compact keep the parser decision".into(),
            attachments: Vec::new(),
        };
        let (result, ()) = tokio::join!(session.send(input), reply);
        result.unwrap();
        assert!(
            lock(&session.shared).starting,
            "the compaction's turn is starting"
        );
    }

    #[tokio::test]
    async fn history_injection_preserves_roles_and_only_falls_back_on_method_not_found() {
        use rein_protocol::MessageRole;
        for code in [None, Some(-32601), Some(-32602)] {
            let mut session = closed_session();
            let (tx, mut rx) = mpsc::channel(1);
            session.stdin_tx = Some(tx);
            lock(&session.shared).session_id = Some("thread_history".into());
            let pending = session.transport.pending.clone();
            let reply = async move {
                let frame: Value = serde_json::from_slice(&rx.recv().await.unwrap()).unwrap();
                assert_eq!(frame["method"], "thread/inject_items");
                assert_eq!(frame["params"]["threadId"], "thread_history");
                let items = &frame["params"]["items"];
                assert_eq!(items[0]["role"], "user");
                assert_eq!(items[0]["content"][0]["type"], "input_text");
                assert_eq!(items[1]["role"], "assistant");
                assert_eq!(
                    items[1]["content"][0],
                    json!({"type":"output_text","text":"reply"})
                );
                let mut response = json!({"id":frame["id"],"result":{}});
                if let Some(code) = code {
                    response["error"] = json!({"code":code,"message":"method not found"});
                }
                resolve_response(&pending, &response);
            };
            let history = [
                (MessageRole::User, "request".into()),
                (MessageRole::Assistant, "reply".into()),
            ];
            let (result, ()) = tokio::join!(session.inject_history(&history), reply);
            match code {
                None => assert!(result.unwrap()),
                Some(-32601) => assert!(!result.unwrap()),
                _ => assert!(result.is_err()),
            }
        }
    }

    #[tokio::test]
    async fn an_untouched_thread_runs_codexs_configured_level_end_to_end() {
        let (mut session, mut turns) = scripted_session();
        // config.toml says `high`; model/list says this model defaults to `low`.
        session.configured_effort = Some("high".into());
        session.catalog = Some(CodexCatalog {
            models: vec!["test".into()],
            listed: true,
            efforts: vec!["low".into(), "high".into()],
            default_effort: Some("low".into()),
            fast: false,
            fast_by_model: BTreeMap::new(),
        });
        let input = |text: &str| UserInput {
            text: text.into(),
            attachments: Vec::new(),
        };

        // Untouched: no level is named, so Codex runs `high` from its config.
        session.send(input("one")).await.expect("sent");
        let first = turns.recv().await.expect("a turn");
        assert!(first.get("effort").is_none(), "{first}");

        // Picked: named.
        session
            .set_reasoning_effort(Some("low"))
            .await
            .expect("level set");
        session.send(input("two")).await.expect("sent");
        assert_eq!(turns.recv().await.expect("a turn")["effort"], "low");

        // Cleared again: the configured level is restored, not model/list's.
        session
            .set_reasoning_effort(None)
            .await
            .expect("level cleared");
        session.send(input("three")).await.expect("sent");
        assert_eq!(turns.recv().await.expect("a turn")["effort"], "high");
    }

    #[test]
    fn the_model_catalogue_names_the_efforts_and_fast_tier_it_supports() {
        let result = json!({
            "data": [
                {
                    "id": "gpt-6.2-sol",
                    "isDefault": true,
                    "defaultReasoningEffort": "low",
                    "supportedReasoningEfforts": [
                        {"reasoningEffort": "low"},
                        {"reasoningEffort": "high"}
                    ],
                    "serviceTiers": [{"id": "priority"}, {"id": "flex"}]
                },
                {
                    "id": "gpt-plain",
                    "isDefault": false,
                    "supportedReasoningEfforts": [],
                    "serviceTiers": []
                }
            ]
        });
        let catalog = catalog_from_model_list(&result, Some("gpt-6.2-sol")).expect("catalogue");
        assert_eq!(catalog.efforts, vec!["low", "high"]);
        assert_eq!(catalog.default_effort.as_deref(), Some("low"));
        assert!(catalog.fast);
        assert_eq!(
            catalog.models,
            vec!["gpt-6.2-sol".to_string(), "gpt-plain".to_string()],
            "the catalogue exposes every id it offers for model validation"
        );
        let plain = catalog_from_model_list(&result, Some("gpt-plain")).expect("catalogue");
        assert!(plain.efforts.is_empty());
        assert!(!plain.fast);
        // An unknown id keeps the id list — the daemon can still offer a switch
        // to a model the CLI lists — but claims nothing about its options.
        let missing = catalog_from_model_list(&result, Some("missing")).expect("catalogue");
        assert_eq!(
            missing.models,
            vec!["gpt-6.2-sol".to_string(), "gpt-plain".to_string()],
            "a model the CLI dropped must not drop the whole catalogue"
        );
        assert!(missing.efforts.is_empty());
        assert!(missing.default_effort.is_none());
        assert!(!missing.fast);
        assert!(
            !missing.listed,
            "no entry means the per-model options are unknown, not empty"
        );
        // Every entry's tier is kept, so the daemon can answer a switch to a
        // model no live session runs.
        assert_eq!(catalog.fast_by_model.get("gpt-6.2-sol"), Some(&true));
        assert_eq!(catalog.fast_by_model.get("gpt-plain"), Some(&false));
        assert_eq!(missing.fast_by_model.get("gpt-plain"), Some(&false));
        assert_eq!(
            missing.fast_by_model.get("gpt-6.2-sol"),
            Some(&true),
            "an unlisted thread model does not drop the other answers"
        );
    }

    #[test]
    fn an_unlisted_model_leaves_its_fast_tier_unknown() {
        let mut session = closed_session();
        let result = json!({
            "data": [
                {"id": "gpt-a", "isDefault": true, "serviceTiers": [{"id": "priority"}]},
                {"id": "gpt-b", "isDefault": false, "serviceTiers": []}
            ]
        });
        session.catalog = catalog_from_model_list(&result, Some("gpt-a"));
        let controls = session.controls().expect("catalogue");
        assert_eq!(controls.fast, Some(true));
        assert_eq!(controls.fast_by_model.get("gpt-b"), Some(&false));

        // The thread's model is not in the catalogue: its tier is unknown, not
        // the harness-wide "Codex has Fast", while the listed models keep the
        // answers their entries gave.
        session.catalog = catalog_from_model_list(&result, Some("gpt-retired"));
        let controls = session.controls().expect("catalogue");
        assert_eq!(controls.fast, None);
        assert_eq!(controls.fast_by_model.get("gpt-a"), Some(&true));
    }

    #[test]
    fn a_failed_catalogue_refresh_clears_the_previous_models_entry() {
        let first = json!({
            "data": [
                {"id": "gpt-a", "isDefault": true, "supportedReasoningEfforts": [{"reasoningEffort": "low"}]},
                {"id": "gpt-b", "isDefault": false, "supportedReasoningEfforts": []}
            ]
        });
        let mut catalog = None;
        refreshed_catalog(&mut catalog, Some(first), Some("gpt-a"));
        assert_eq!(catalog.as_ref().expect("catalogue").efforts, vec!["low"]);

        // The next fetch failed: keeping gpt-a's entry would validate the new
        // model against efforts it may not offer.
        refreshed_catalog(&mut catalog, None, Some("gpt-b"));
        assert!(catalog.is_none(), "a failed refresh cleared the catalogue");
    }

    #[test]
    fn a_model_the_catalogue_does_not_list_is_refused() {
        let result = json!({
            "data": [
                {"id": "gpt-a", "isDefault": true},
                {"id": "gpt-b", "isDefault": false}
            ]
        });
        let catalog = catalog_from_model_list(&result, Some("gpt-a")).expect("catalogue");
        let refusal = unknown_codex_model(Some(&catalog), "gpt-typo").expect("refused");
        assert!(
            refusal.contains("gpt-typo") && refusal.contains("gpt-a") && refusal.contains("gpt-b"),
            "the refusal names the id and the catalogue: {refusal}"
        );
        assert!(unknown_codex_model(Some(&catalog), "gpt-b").is_none());
        assert!(
            unknown_codex_model(Some(&catalog), "default").is_none(),
            "the CLI's default alias is not a catalogue entry"
        );
        // Without a catalogue nothing is refused on a guess.
        assert!(unknown_codex_model(None, "anything").is_none());
    }
}

#[cfg(all(test, unix))]
mod instructions_tests;
#[cfg(all(test, unix))]
mod transport_tests;

/// Capacity retries against a fake app-server (ADR-212).
#[cfg(all(test, unix))]
mod capacity_session_tests {
    use super::*;
    use crate::SteerWrite;
    use std::time::Duration;

    /// The fake's script. The person's turn (`turn-1`) runs `@FIRST@`, by
    /// default a failure at capacity with both signals: the `error` notice
    /// and the failed `turn/completed`. Each retry (a `turn/start` with empty
    /// input) runs `@RETRY@` as `turn-<n>`, answering with `ok` or `refuse`.
    /// A steer is answered, then runs `@STEER@`; `$s` counts steers.
    const SCRIPT: &str = r#"#!/bin/sh
cap='{"message":"Selected model is at capacity. Please try a different model.","codexErrorInfo":"serverOverloaded"}'
plain='{"message":"upstream failure","codexErrorInfo":null}'
start() {
  printf '{"method":"turn/started","params":{"threadId":"thread-1","turn":{"id":"%s"}}}\n' "$1"
}
notice() {
  printf '{"method":"error","params":{"threadId":"thread-1","turnId":"%s","willRetry":false,"error":%s}}\n' "$1" "$cap"
}
failed() {
  printf '{"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"%s","status":"failed","durationMs":1000,"error":%s}}}\n' "$1" "$2"
}
fail() {
  start "$1"; notice "$1"; failed "$1" "$cap"
}
completed() {
  printf '{"method":"turn/completed","params":{"threadId":"thread-1","turn":{"id":"%s","status":"completed"}}}\n' "$1"
}
finish() {
  printf '{"method":"item/agentMessage/delta","params":{"threadId":"thread-1","turnId":"%s","itemId":"m-%s","delta":"done"}}\n' "$1" "$1"
  completed "$1"
}
approvals() {
  printf '{"id":"ap-root","method":"item/commandExecution/requestApproval","params":{"threadId":"thread-1","turnId":"%s","itemId":"cmd-root","command":"ls"}}\n' "$1"
  printf '{"id":"ap-child","method":"item/commandExecution/requestApproval","params":{"threadId":"child-1","turnId":"child-turn","itemId":"cmd-child","command":"ls"}}\n'
}
ok() {
  printf '{"id":%s,"result":{"turn":{"id":"%s"}}}\n' "$id" "$1"
}
refuse() {
  printf '{"id":%s,"error":{"code":-32603,"message":"rejected the request with detail"}}\n' "$id"
}
n=1
s=0
while IFS= read -r line; do
  printf '%s\n' "$line" >> "@LOG@"
  id=$(printf '%s' "$line" | sed -n 's/^{"id":\([0-9][0-9]*\),.*/\1/p')
  case "$line" in
    *'"method":"initialize"'*)
      printf '{"id":%s,"result":{}}\n' "$id" ;;
    *'"method":"thread/start"'*)
      printf '{"id":%s,"result":{"thread":{"id":"thread-1","model":"gpt-6.1"}}}\n' "$id" ;;
    *'"method":"model/list"'*)
      printf '{"id":%s,"result":{"data":[]}}\n' "$id" ;;
    *'"method":"config/read"'*)
      printf '{"id":%s,"result":{"config":{}}}\n' "$id" ;;
    *'"method":"turn/interrupt"'*)
      printf '{"id":%s,"result":{}}\n' "$id" ;;
    *'"method":"turn/steer"'*)
      s=$((s+1))
      printf '{"id":%s,"result":{"turnId":"turn-%s"}}\n' "$id" "$n"
      @STEER@ ;;
    *'"method":"turn/start"'*'"input":[]'*)
      n=$((n+1))
      @RETRY@ ;;
    *'"method":"turn/start"'*)
      ok turn-1
      printf '%s\n' '@OPENING@'
      @FIRST@ ;;
  esac
done
"#;

    /// A retry the replacement turn completes.
    const RETRY_COMPLETES: &str = r#"ok "turn-$n"; start "turn-$n"; finish "turn-$n""#;
    /// A retry whose replacement keeps running.
    const RETRY_RUNS: &str = r#"ok "turn-$n"; start "turn-$n""#;

    fn user_item(method: &str, turn: &str, tag: Option<&str>) -> Value {
        let mut frame = include_str!("../tests/fixtures/codex/basic.ndjson")
            .lines()
            .map(|line| serde_json::from_str::<Value>(line).unwrap())
            .find(|line| {
                line["method"] == method && line["params"]["item"]["type"] == "userMessage"
            })
            .expect("recorded user message");
        frame["params"]["threadId"] = json!("thread-1");
        frame["params"]["turnId"] = json!(turn);
        *frame["params"]["item"]
            .get_mut("clientId")
            .expect("recorded client id") = json!(tag);
        frame
    }

    struct Fake {
        _workspace: tempfile::TempDir,
        log: PathBuf,
        session: Box<dyn crate::HarnessSession>,
        events: BoxStream<'static, HarnessEvent>,
    }

    impl Fake {
        async fn start(retry: &str, steer: &str, base: Duration) -> Self {
            Self::with_first("fail turn-1", retry, steer, base).await
        }

        async fn with_first(first: &str, retry: &str, steer: &str, base: Duration) -> Self {
            Self::with_opening(
                first,
                retry,
                steer,
                base,
                user_item("item/started", "turn-1", None),
            )
            .await
        }

        async fn with_opening(
            first: &str,
            retry: &str,
            steer: &str,
            base: Duration,
            opening: Value,
        ) -> Self {
            let workspace = tempfile::tempdir().expect("tempdir");
            let log = workspace.path().join("frames.log");
            let path = workspace.path().join("codex");
            let script = SCRIPT
                .replace("@LOG@", &log.display().to_string())
                .replace("@OPENING@", &opening.to_string())
                .replace("@FIRST@", first)
                .replace("@RETRY@", retry)
                .replace("@STEER@", steer);
            crate::test_scripts::write_script(&path, &script);
            let harness = CodexHarness::with_install(HarnessInstall {
                path,
                version: "0.0.0-fake".into(),
            })
            .with_capacity_policy(capacity::CapacityPolicy {
                max_attempts: 5,
                base,
                cap: base * 4,
            });
            let mut spec = crate::test_spec();
            spec.workspace = workspace.path().to_path_buf();
            spec.model = "gpt-6.1".into();
            spec.mcp_endpoint = None;
            let mut session = harness.start_session(spec).await.expect("start");
            let events = session.events();
            session
                .send(UserInput {
                    text: "hi".into(),
                    attachments: Vec::new(),
                })
                .await
                .expect("send");
            Self {
                _workspace: workspace,
                log,
                session,
                events,
            }
        }

        /// Events up to and including the turn's completion, then whatever
        /// follows within a short grace.
        async fn until_completed(&mut self) -> Vec<HarnessEvent> {
            let mut seen = self
                .until(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
                .await;
            while let Ok(Some(event)) =
                tokio::time::timeout(Duration::from_millis(300), self.events.next()).await
            {
                seen.push(event);
            }
            seen
        }

        async fn until_retry(&mut self) -> Vec<HarnessEvent> {
            self.until(|event| matches!(event, HarnessEvent::ProviderRetry { .. }))
                .await
        }

        /// Events up to and including the first that `done` accepts.
        async fn until(&mut self, done: impl Fn(&HarnessEvent) -> bool) -> Vec<HarnessEvent> {
            let mut seen = Vec::new();
            loop {
                let event = tokio::time::timeout(Duration::from_secs(15), self.events.next())
                    .await
                    .unwrap_or_else(|_| panic!("the awaited event in time: {seen:?}"))
                    .unwrap_or_else(|| panic!("the stream stays open: {seen:?}"));
                let last = done(&event);
                seen.push(event);
                if last {
                    return seen;
                }
            }
        }

        fn turn_starts(&self) -> Vec<Value> {
            self.frames("turn/start")
        }

        fn frames(&self, method: &str) -> Vec<Value> {
            std::fs::read_to_string(&self.log)
                .unwrap_or_default()
                .lines()
                .filter_map(|line| serde_json::from_str::<Value>(line).ok())
                .filter(|frame| frame["method"] == method)
                .collect()
        }

        /// A steer the daemon tags, as it does for every steer, which must
        /// return at once.
        async fn steer(&mut self, text: &str, tag: &str) -> SteerWrite {
            tokio::time::timeout(
                Duration::from_secs(1),
                self.session.steer_tagged(
                    UserInput {
                        text: text.into(),
                        attachments: Vec::new(),
                    },
                    tag,
                ),
            )
            .await
            .expect("a steer never waits for the retry")
            .expect("the steer is taken")
        }

        async fn stop(&mut self) {
            tokio::time::timeout(Duration::from_secs(1), self.session.interrupt())
                .await
                .expect("Stop returns at once")
                .expect("Stop is accepted");
        }
    }

    fn completions(events: &[HarnessEvent]) -> Vec<TurnStatus> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::TurnCompleted { status, .. } => Some(*status),
                _ => None,
            })
            .collect()
    }

    fn completed_duration(events: &[HarnessEvent]) -> Option<u64> {
        events.iter().find_map(|event| match event {
            HarnessEvent::TurnCompleted { usage, .. } => Some(usage.duration_ms),
            _ => None,
        })
    }

    fn retries(events: &[HarnessEvent]) -> Vec<(Option<u32>, Option<u32>)> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ProviderRetry {
                    attempt,
                    max_attempts,
                    ..
                } => Some((*attempt, *max_attempts)),
                _ => None,
            })
            .collect()
    }

    fn error_messages(events: &[HarnessEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::Error { message, .. } => Some(message.clone()),
                _ => None,
            })
            .collect()
    }

    fn errors(events: &[HarnessEvent]) -> usize {
        error_messages(events).len()
    }

    fn native_turns(events: &[HarnessEvent]) -> Vec<String> {
        events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::NativeTurnId { turn_id } => Some(turn_id.clone()),
                _ => None,
            })
            .collect()
    }

    /// Each steer receipt, in order, and whether it came before the turn's
    /// completion.
    fn receipts(events: &[HarnessEvent]) -> Vec<(String, bool, bool)> {
        let end = events
            .iter()
            .position(|event| matches!(event, HarnessEvent::TurnCompleted { .. }))
            .unwrap_or(usize::MAX);
        events
            .iter()
            .enumerate()
            .filter_map(|(index, event)| match event {
                HarnessEvent::SteerReceipt { steer_id, accepted } => {
                    Some((steer_id.clone(), *accepted, index < end))
                }
                _ => None,
            })
            .collect()
    }

    #[test]
    fn only_a_matching_user_message_can_confirm_an_ordinary_steer_once() {
        let mut state = SharedState::new();
        state.session_id = Some("thread-1".into());
        state.turn_id = Some("turn".into());
        let flag = Arc::new(AtomicBool::new(false));
        state
            .steer_echoes
            .insert("tag".into(), ("turn".into(), flag.clone()));
        let item = |method: &str, turn: &str, tag: &str| user_item(method, turn, Some(tag));
        assert!(
            state
                .steer_echo(&item("item/started", "other", "tag"))
                .is_none()
        );
        assert!(
            state
                .steer_echo(&item("item/started", "turn", "other"))
                .is_none()
        );
        assert!(matches!(
            state.steer_echo(&item("item/started", "turn", "tag")),
            Some(HarnessEvent::SteerReceipt { accepted: true, .. })
        ));
        assert!(flag.load(Ordering::Acquire));
        assert!(
            state
                .steer_echo(&item("item/completed", "turn", "tag"))
                .is_none()
        );
    }

    #[tokio::test]
    async fn a_server_without_client_ids_confirms_ordinary_and_held_steers_by_reply() {
        let mut opening = user_item("item/started", "turn-1", None);
        opening["params"]["item"]
            .as_object_mut()
            .unwrap()
            .remove("clientId");
        let mut ordinary = Fake::with_opening(
            "start turn-1",
            RETRY_RUNS,
            "completed turn-1",
            Duration::from_millis(10),
            opening.clone(),
        )
        .await;
        assert_eq!(ordinary.steer("one", "qm_1").await, SteerWrite::Delivered);
        assert!(receipts(&ordinary.until_completed().await).is_empty());

        let mut held = Fake::with_opening(
            "fail turn-1",
            RETRY_RUNS,
            "completed turn-2",
            Duration::from_millis(300),
            opening,
        )
        .await;
        held.until_retry().await;
        assert_eq!(held.steer("two", "qm_2").await, SteerWrite::Pending);
        assert_eq!(
            receipts(&held.until_completed().await),
            vec![("qm_2".to_owned(), true, true)]
        );
    }

    #[tokio::test]
    async fn recorded_codex_user_items_confirm_an_ordinary_steer_once() {
        let started = user_item("item/started", "turn-1", Some("qm_1"));
        let completed = user_item("item/completed", "turn-1", Some("qm_1"));
        let steer = format!(r#"printf '%s\n' '{started}' '{completed}'; completed turn-1"#);
        let mut fake = Fake::with_first(
            "start turn-1",
            RETRY_RUNS,
            &steer,
            Duration::from_millis(10),
        )
        .await;
        assert_eq!(fake.steer("follow-up", "qm_1").await, SteerWrite::Pending);
        assert_eq!(
            receipts(&fake.until_completed().await),
            vec![("qm_1".to_owned(), true, true)]
        );
    }

    #[tokio::test]
    async fn an_ordinary_rpc_success_without_a_user_item_keeps_the_steer_pending() {
        let mut fake = Fake::with_first(
            "start turn-1",
            RETRY_RUNS,
            "completed turn-1",
            Duration::from_millis(10),
        )
        .await;
        assert_eq!(fake.steer("follow-up", "qm_1").await, SteerWrite::Pending);
        let events = fake.until_completed().await;
        assert!(receipts(&events).is_empty());
        assert_eq!(
            fake.frames("turn/steer")[0]["params"]["clientUserMessageId"],
            "qm_1"
        );
    }

    /// One failed attempt, one empty-input retry that works: the person
    /// sees one completed turn and no failure, and the message is sent once.
    #[tokio::test]
    async fn a_turn_at_capacity_is_retried_with_empty_input_and_completes_once() {
        let mut fake = Fake::start(RETRY_COMPLETES, ":", Duration::from_millis(10)).await;
        let events = fake.until_completed().await;
        assert_eq!(completions(&events), vec![TurnStatus::Completed]);
        assert_eq!(errors(&events), 0, "{events:?}");
        assert_eq!(retries(&events), vec![(Some(1), Some(5))]);
        assert_eq!(native_turns(&events), vec!["turn-1", "turn-2"]);
        assert!(
            events
                .iter()
                .any(|event| matches!(event, HarnessEvent::TextDelta { text } if text == "done"))
        );
        assert_eq!(completed_duration(&events), Some(1_000), "both attempts");

        let starts = fake.turn_starts();
        assert_eq!(starts.len(), 2, "{starts:?}");
        assert_ne!(starts[0]["params"]["input"], json!([]));
        assert_eq!(starts[1]["params"]["input"], json!([]));
        assert_eq!(starts[1]["params"]["threadId"], "thread-1");
        assert_eq!(starts[1]["params"]["model"], starts[0]["params"]["model"]);
        // The rewind boundary is the turn that holds the person's message;
        // a revert to it drops the replacement too. (A fork names the
        // replacement through its `NativeTurnId`, checked above.)
        assert_eq!(
            fake.session.provider_turn().turn_id.as_deref(),
            Some("turn-1")
        );
        let _ = fake.session.shutdown().await;
    }

    /// Either overload signal alone is enough: the `error` notice before a
    /// failed completion that names some other error, or the failed
    /// completion with no notice.
    #[tokio::test]
    async fn each_overload_signal_alone_starts_a_retry() {
        for first in [
            r#"start turn-1; notice turn-1; failed turn-1 "$plain""#,
            r#"start turn-1; failed turn-1 "$cap""#,
        ] {
            let mut fake =
                Fake::with_first(first, RETRY_COMPLETES, ":", Duration::from_millis(10)).await;
            let events = fake.until_completed().await;
            assert_eq!(retries(&events), vec![(Some(1), Some(5))], "{first}");
            assert_eq!(completions(&events), vec![TurnStatus::Completed], "{first}");
            assert_eq!(errors(&events), 0, "{first}: {events:?}");
            assert_eq!(fake.turn_starts().len(), 2, "{first}");
            let _ = fake.session.shutdown().await;
        }
    }

    /// Five retries at most; then the turn fails with Codex's own words.
    #[tokio::test]
    async fn capacity_retries_end_after_five_with_the_failure() {
        let mut fake = Fake::start(
            r#"ok "turn-$n"; fail "turn-$n""#,
            ":",
            Duration::from_millis(5),
        )
        .await;
        let events = fake.until_completed().await;
        assert_eq!(
            retries(&events),
            (1..=5).map(|n| (Some(n), Some(5))).collect::<Vec<_>>()
        );
        assert_eq!(completions(&events), vec![TurnStatus::Failed]);
        let messages = error_messages(&events);
        assert_eq!(messages.len(), 1, "{events:?}");
        assert!(messages[0].contains("at capacity"), "{messages:?}");
        assert_eq!(fake.turn_starts().len(), 6);
        assert_eq!(completed_duration(&events), Some(6_000), "every attempt");
        let _ = fake.session.shutdown().await;
    }

    /// Codex repeating the failed completion while the retry waits schedules
    /// no second retry and never ends the replacement (t3code #25611).
    #[tokio::test]
    async fn a_repeated_failed_completion_schedules_one_retry() {
        let mut fake = Fake::with_first(
            r#"fail turn-1; failed turn-1 "$cap""#,
            RETRY_COMPLETES,
            ":",
            Duration::from_millis(200),
        )
        .await;
        let events = fake.until_completed().await;
        assert_eq!(retries(&events), vec![(Some(1), Some(5))], "{events:?}");
        assert_eq!(completions(&events), vec![TurnStatus::Completed]);
        assert_eq!(errors(&events), 0, "{events:?}");
        // Let a second retry, if one had been scheduled, start.
        tokio::time::sleep(Duration::from_millis(600)).await;
        assert_eq!(fake.turn_starts().len(), 2);
        let _ = fake.session.shutdown().await;
    }

    /// A repeated completion of a turn that already ended is not a second
    /// end of the person's turn.
    #[tokio::test]
    async fn a_repeated_completion_ends_the_turn_once() {
        let mut fake = Fake::with_first(
            "start turn-1; finish turn-1; completed turn-1",
            ":",
            ":",
            Duration::from_millis(10),
        )
        .await;
        let events = fake.until_completed().await;
        assert_eq!(
            completions(&events),
            vec![TurnStatus::Completed],
            "{events:?}"
        );
        let _ = fake.session.shutdown().await;
    }

    /// Stop during the backoff ends the turn at once and starts nothing; the
    /// failed attempt's time still counts.
    #[tokio::test]
    async fn stop_during_the_backoff_starts_no_retry() {
        let mut fake = Fake::start(RETRY_COMPLETES, ":", Duration::from_secs(20)).await;
        fake.until_retry().await;
        fake.stop().await;
        let started = tokio::time::Instant::now();
        let events = fake.until_completed().await;
        assert!(
            started.elapsed() < Duration::from_secs(5),
            "Stop ended the wait"
        );
        assert_eq!(completions(&events), vec![TurnStatus::Interrupted]);
        assert_eq!(errors(&events), 0, "{events:?}");
        assert_eq!(completed_duration(&events), Some(1_000));
        assert_eq!(
            fake.session.last_turn().map(|turn| turn.duration_ms),
            Some(1_000)
        );
        assert_eq!(fake.turn_starts().len(), 1, "no retry was started");
        // Nothing is running, so a steer now is declined.
        assert!(matches!(
            fake.session
                .steer(UserInput {
                    text: "late".into(),
                    attachments: Vec::new(),
                })
                .await,
            Err(HarnessError::Unsupported { .. })
        ));
        let _ = fake.session.shutdown().await;
    }

    /// A retry Codex refuses fails the turn with the capacity failure, once,
    /// never Codex's words about the refused request.
    #[tokio::test]
    async fn a_refused_retry_fails_the_turn_with_the_capacity_failure() {
        let mut fake = Fake::start("refuse", ":", Duration::from_millis(10)).await;
        let events = fake.until_completed().await;
        assert_eq!(retries(&events), vec![(Some(1), Some(5))]);
        assert_eq!(completions(&events), vec![TurnStatus::Failed]);
        let messages = error_messages(&events);
        assert_eq!(messages.len(), 1, "{events:?}");
        assert!(messages[0].contains("at capacity"), "{messages:?}");
        assert!(!messages[0].contains("rejected"), "{messages:?}");
        assert_eq!(completed_duration(&events), Some(1_000));
        assert_eq!(fake.turn_starts().len(), 2);
        let _ = fake.session.shutdown().await;
    }

    /// Steers sent while the retry waits are pending at once, then reach the
    /// replacement turn in order, each answered ahead of the turn's end.
    #[tokio::test]
    async fn steers_during_the_backoff_reach_the_replacement_in_order() {
        let echo = user_item("item/started", "turn-2", Some("qm_%s"));
        let steer = format!(
            r#"printf '{echo}\n' "$s"
              if [ "$s" -ge 2 ]; then finish "turn-$n"; fi"#
        );
        let mut fake = Fake::start(RETRY_RUNS, &steer, Duration::from_millis(300)).await;
        fake.until_retry().await;
        assert_eq!(fake.steer("first", "qm_1").await, SteerWrite::Pending);
        assert_eq!(fake.steer("second", "qm_2").await, SteerWrite::Pending);
        let events = fake.until_completed().await;
        assert_eq!(completions(&events), vec![TurnStatus::Completed]);
        assert_eq!(
            receipts(&events),
            vec![
                ("qm_1".to_owned(), true, true),
                ("qm_2".to_owned(), true, true)
            ],
            "{events:?}"
        );
        let steers = fake.frames("turn/steer");
        assert_eq!(steers.len(), 2, "{steers:?}");
        assert_eq!(steers[0]["params"]["clientUserMessageId"], "qm_1");
        assert_eq!(steers[1]["params"]["clientUserMessageId"], "qm_2");
        for (steer, text) in steers.iter().zip(["first", "second"]) {
            assert_eq!(steer["params"]["expectedTurnId"], "turn-2");
            assert_eq!(steer["params"]["input"][0]["text"], text, "{steer}");
        }
        let _ = fake.session.shutdown().await;
    }

    /// Acknowledging the RPC alone does not prove the item was delivered.
    #[tokio::test]
    async fn a_replacement_that_ends_without_an_echo_leaves_the_steer_uncertain() {
        let mut fake = Fake::start(
            RETRY_RUNS,
            r#"finish "turn-$n""#,
            Duration::from_millis(300),
        )
        .await;
        fake.until_retry().await;
        assert_eq!(fake.steer("also this", "qm_1").await, SteerWrite::Pending);
        let events = fake.until_completed().await;
        assert_eq!(completions(&events), vec![TurnStatus::Completed]);
        assert!(receipts(&events).is_empty(), "{events:?}");
        let _ = fake.session.shutdown().await;
    }

    /// Steer then Stop during a 30 s backoff, as one connection sends them:
    /// the steer returns at once (the daemon's session lock is never held
    /// for the wait), Stop ends the turn, no replacement starts, and the
    /// steer is declined ahead of the turn's end.
    #[tokio::test]
    async fn steer_then_stop_during_a_long_backoff_declines_the_steer() {
        let mut fake = Fake::start(RETRY_COMPLETES, ":", Duration::from_secs(30)).await;
        fake.until_retry().await;
        assert_eq!(fake.steer("also this", "qm_1").await, SteerWrite::Pending);
        fake.stop().await;
        let events = fake.until_completed().await;
        assert_eq!(completions(&events), vec![TurnStatus::Interrupted]);
        assert_eq!(receipts(&events), vec![("qm_1".to_owned(), false, true)]);
        assert_eq!(fake.turn_starts().len(), 1, "no replacement started");
        assert!(fake.frames("turn/steer").is_empty());
        let _ = fake.session.shutdown().await;
    }

    /// Codex exiting during the backoff declines the held steer before the
    /// close is reported.
    #[tokio::test]
    async fn a_steer_held_when_codex_exits_is_declined() {
        let mut fake = Fake::with_first(
            "fail turn-1; sleep 2; exit 0",
            RETRY_COMPLETES,
            ":",
            Duration::from_secs(20),
        )
        .await;
        fake.until_retry().await;
        assert_eq!(fake.steer("also this", "qm_1").await, SteerWrite::Pending);
        let events = fake
            .until(|event| matches!(event, HarnessEvent::TransportClosed { .. }))
            .await;
        assert_eq!(receipts(&events), vec![("qm_1".to_owned(), false, true)]);
        let _ = fake.session.shutdown().await;
    }

    /// Codex exiting between a capacity notice and its turn's end: the
    /// notice is still shown.
    #[tokio::test]
    async fn a_capacity_notice_is_shown_when_codex_exits_before_the_end() {
        let mut fake = Fake::with_first(
            "start turn-1; notice turn-1; exit 0",
            ":",
            ":",
            Duration::from_millis(10),
        )
        .await;
        let events = fake
            .until(|event| matches!(event, HarnessEvent::TransportClosed { .. }))
            .await;
        let messages = error_messages(&events);
        assert_eq!(messages.len(), 1, "{events:?}");
        assert!(messages[0].contains("at capacity"), "{messages:?}");
        let _ = fake.session.shutdown().await;
    }

    /// The failed attempt's own approval is withdrawn and can no longer be
    /// answered; a subagent's keeps its card.
    #[tokio::test]
    async fn a_capacity_failure_withdraws_only_the_root_approvals() {
        let mut fake = Fake::with_first(
            "start turn-1; approvals turn-1; notice turn-1; failed turn-1 \"$cap\"",
            RETRY_COMPLETES,
            ":",
            Duration::from_secs(20),
        )
        .await;
        let events = fake.until_retry().await;
        let requested: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ApprovalRequested { approval_id, .. } => Some(approval_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(requested, vec!["cmd-root", "cmd-child"], "{events:?}");
        let withdrawn: Vec<&str> = events
            .iter()
            .filter_map(|event| match event {
                HarnessEvent::ApprovalWithdrawn { approval_id } => Some(approval_id.as_str()),
                _ => None,
            })
            .collect();
        assert_eq!(withdrawn, vec!["cmd-root"]);
        assert!(matches!(
            fake.session
                .respond_approval("cmd-root", ApprovalDecision::Approve, None)
                .await,
            Err(HarnessError::Unsupported { .. })
        ));
        fake.session
            .respond_approval("cmd-child", ApprovalDecision::Approve, None)
            .await
            .expect("the subagent's approval is still answerable");
        fake.stop().await;
        let _ = fake.session.shutdown().await;
    }

    /// Once the retry started, Stop names the replacement, not the failed turn.
    #[tokio::test]
    async fn stop_after_the_retry_started_names_the_replacement() {
        let mut fake = Fake::start(RETRY_RUNS, ":", Duration::from_millis(300)).await;
        fake.until_retry().await;
        // Wait for the replacement to be running, then stop it.
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        while fake.turn_starts().len() < 2 {
            assert!(tokio::time::Instant::now() < deadline, "the retry started");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(200)).await;
        fake.session.interrupt().await.expect("Stop");
        let deadline = tokio::time::Instant::now() + Duration::from_secs(10);
        loop {
            let interrupts = fake.frames("turn/interrupt");
            if let Some(frame) = interrupts.last() {
                assert_eq!(frame["params"]["turnId"], "turn-2");
                break;
            }
            assert!(tokio::time::Instant::now() < deadline, "Stop was sent");
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        let _ = fake.session.shutdown().await;
    }
}
