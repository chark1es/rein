//! The ACP transport: spawn, JSON-RPC correlation, scoped `fs/*`, and events.
//!
//! One [`AcpClient`] owns one agent process. Requests are correlated by
//! monotonic JSON-RPC ids; notifications are parsed into [`AcpEvent`]; inbound
//! agent requests are either answered here (`fs/read_text_file`,
//! `fs/write_text_file`) or surfaced to the adapter
//! (`session/request_permission`). Unknown client methods get a JSON-RPC
//! method-not-found error instead of being silently dropped.

use std::collections::{BTreeMap, HashMap};
use std::path::{Component, Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, AtomicUsize, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use serde_json::{Map, Value, json};
#[cfg(test)]
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::io::{AsyncRead, AsyncWrite, AsyncWriteExt};
use tokio::sync::{mpsc, oneshot};

use super::process::{GroupSignal, StderrRing, signal_group, spawn_agent, spawn_stderr_reader};
use super::protocol::{
    ACP_PROTOCOL_VERSION, AcpCommand, AcpPermissionRequest, AcpPromptResult, AcpServerInfo,
    AcpSessionInfo, AcpUpdate, AgentCapabilities, JSONRPC_VERSION, PromptContent, field,
    parse_session_update, string_field,
};
use crate::{TransportCloseKind, TransportHealth};

const DEFAULT_EVENT_CAPACITY: usize = 1_024;
/// How many ordinary session updates the reader may have queued ahead of the
/// forwarder, as a multiple of the session event capacity.
///
/// The reader must never block on the consumer: a reply behind a flood of
/// updates still has to be read and resolved, which is why it queues instead of
/// sending into the session channel itself. That queue needs a bound of its
/// own, or an agent that streams faster than the bridge drains grows memory
/// without limit. Four session queues is far more than one turn's live output,
/// and the history replayed by `session/load` is dropped by the load path
/// before it reaches here. On overflow the newest ordinary update is dropped and
/// counted.
///
/// The events that decide what a request means or report that the transport is
/// gone do not share that queue: they have their own reserved paths (see
/// `is_terminal_report`), so a flood of text cannot park a permission handshake,
/// the close notice or the exit report behind it.
const READER_QUEUE_MULTIPLE: usize = 4;
/// How many permission requests the reserved reader queue may hold.
///
/// A permission handshake decides what a request means, so it must not wait
/// behind a flood of session updates. An agent that asks thousands of times
/// without waiting for answers would still grow the queue without limit, so the
/// newest request is dropped and counted once this many are waiting. The
/// terminal reports (`TransportClosed`, `Closed` and `Exited`) are not counted
/// against this bound: a death is never dropped, and a permission backlog never
/// delays it.
const RESERVED_QUEUE_CAPACITY: usize = 64;
const FRAME_CHANNEL_CAPACITY: usize = 256;
const INITIALIZE_TIMEOUT: Duration = Duration::from_secs(30);
const SESSION_TIMEOUT: Duration = Duration::from_secs(120);
const REPLAY_CEILING: Duration = Duration::from_secs(30 * 60);
const SHUTDOWN_GRACE: Duration = Duration::from_secs(5);
/// How long a prompt may wait for the agent's stdin to accept it.
///
/// The daemon holds the session while `send` runs, so an agent that stops
/// reading must not hold Stop and shutdown forever. On timeout the process is
/// killed, which also guarantees a half-written frame is never delivered. The
/// same deadline bounds every other frame's enqueue (notifications, cancels,
/// mode and model changes, `session/close`), so a full writer queue can never
/// stall a Stop.
const PROMPT_WRITE_TIMEOUT: Duration = Duration::from_secs(10);
const KILL_GRACE: Duration = Duration::from_secs(2);
/// How long an agent may take to say that it queued a steer.
const STEER_TIMEOUT: Duration = Duration::from_secs(8);
/// The one deadline a Stop's or a shutdown's `cancelled` permission answers
/// share: to be queued, and for a shutdown also to be written. Well inside the
/// desktop's quit budget.
const CANCEL_ANSWER_GRACE: Duration = Duration::from_secs(2);
const MAX_READ_BYTES: u64 = 8 * 1024 * 1024;
/// A shorter credential is left alone: taking `1` out would garble the text.
const HIDDEN_CREDENTIAL_BYTES: usize = 6;
/// How many sessions of one process the reader keeps announcements for. An
/// agent can run subagents in sessions of their own.
const ANNOUNCED_SESSIONS: usize = 64;
/// How long the supervisor waits for the stderr reader to drain after exit.
///
/// A grandchild can inherit the agent's stderr and hold the pipe open past the
/// process's exit; the bound keeps the exit report from waiting on it.
const STDERR_DRAIN_GRACE: Duration = Duration::from_millis(500);

/// Environment variables an agent process should not inherit from rein.
///
/// Nested agent sessions can otherwise believe they were launched from
/// another agent's terminal; any ACP agent may wrap Claude Code. The adapter
/// adds harness-specific entries.
const DEFAULT_SCRUBBED_ENV: &[&str] = crate::claude_code::CLAUDE_PARENT_ENV;

/// How to spawn one ACP agent.
#[derive(Clone, Debug)]
pub struct AcpClientConfig {
    /// Absolute path to the agent executable.
    pub program: PathBuf,
    /// Arguments passed to the executable.
    pub args: Vec<String>,
    /// Workspace root; `fs/*` requests are confined to this directory.
    pub workspace: PathBuf,
    /// Extra environment variables for the child.
    pub env: BTreeMap<String, String>,
    /// Environment variables removed from the inherited environment.
    pub scrubbed_env: Vec<String>,
    /// Client name reported in `initialize`.
    pub client_name: String,
    /// Client version reported in `initialize`.
    pub client_version: String,
    /// Advertise `fs/read_text_file` support.
    pub fs_read: bool,
    /// Advertise `fs/write_text_file` support.
    pub fs_write: bool,
    /// The project's other folders (ADR-278): `fs/*` requests may read all of
    /// them and write the ones that are not read only.
    pub extra_dirs: Vec<crate::extra_dirs::ExtraDir>,
    /// Capacity of the event channel.
    pub event_capacity: usize,
    /// Values left out of the agent's stderr that rein quotes.
    pub hidden: crate::HiddenValues,
    /// The agent this is, when rein supports it by name.
    pub(crate) vendor: super::AcpVendor,
}

impl AcpClientConfig {
    /// `text` without the credentials this agent was started with, its own
    /// and the ones it inherited.
    fn hide_credentials(&self, text: &str) -> String {
        let inherited = std::env::vars_os().filter_map(|(name, value)| {
            Some((name.into_string().ok()?, value.into_string().ok()?))
        });
        let mut values: Vec<String> = self
            .env
            .clone()
            .into_iter()
            .chain(inherited)
            .filter(|(name, _)| super::rpc_error::names_a_secret(name))
            .map(|(_, value)| value.trim().to_owned())
            .filter(|value| value.len() >= HIDDEN_CREDENTIAL_BYTES)
            .collect();
        // Longest first, so a value inside another leaves nothing of it.
        values.sort_by_key(|value| std::cmp::Reverse(value.len()));
        values.iter().fold(self.hidden.redact(text), |text, value| {
            text.replace(value.as_str(), "[redacted]")
        })
    }

    /// Creates a configuration for `program` rooted at `workspace`.
    pub fn new(program: impl Into<PathBuf>, workspace: impl Into<PathBuf>) -> Self {
        Self {
            program: program.into(),
            args: Vec::new(),
            workspace: workspace.into(),
            env: BTreeMap::new(),
            scrubbed_env: DEFAULT_SCRUBBED_ENV
                .iter()
                .map(|key| (*key).into())
                .collect(),
            client_name: "rein".into(),
            client_version: env!("CARGO_PKG_VERSION").into(),
            fs_read: true,
            fs_write: true,
            extra_dirs: Vec::new(),
            event_capacity: DEFAULT_EVENT_CAPACITY,
            hidden: crate::HiddenValues::default(),
            vendor: super::AcpVendor::default(),
        }
    }

    /// Appends one argument.
    pub fn arg(mut self, arg: impl Into<String>) -> Self {
        self.args.push(arg.into());
        self
    }

    /// Appends several arguments.
    pub fn args(mut self, args: impl IntoIterator<Item = impl Into<String>>) -> Self {
        self.args.extend(args.into_iter().map(Into::into));
        self
    }

    /// Sets one environment variable.
    pub fn env(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.env.insert(key.into(), value.into());
        self
    }

    /// Adds one environment variable to scrub.
    pub fn scrub(mut self, key: impl Into<String>) -> Self {
        self.scrubbed_env.push(key.into());
        self
    }
}

/// ACP transport or protocol failure.
#[derive(Debug, thiserror::Error)]
pub enum AcpError {
    /// The agent process could not be spawned.
    #[error("failed to spawn {program}: {message}")]
    Spawn {
        /// Executable that failed.
        program: String,
        /// Underlying failure.
        message: String,
    },
    /// The transport exited or the request channel closed.
    #[error("ACP transport closed: {message}")]
    Closed {
        /// What closed.
        message: String,
        /// Which part of the transport the bridge observed closing.
        ///
        /// A stdout close is an EOF, a failed write is a write failure and a
        /// reaped process is the exit report. The prompt path reports this kind
        /// on its own death so a stdout close is never mistaken for a writer
        /// failure.
        kind: TransportCloseKind,
    },
    /// A frame did not match the protocol.
    #[error("ACP protocol error: {message}")]
    Protocol {
        /// What was wrong.
        message: String,
    },
    /// The agent answered with a JSON-RPC error.
    #[error("ACP agent error {code}: {message}{}", super::rpc_error::after_message(.reason))]
    Rpc {
        /// JSON-RPC error code.
        code: i64,
        /// Error message.
        message: String,
        /// The plain-text reason in `data`, short and without secrets. Unlike
        /// `data` it can be shown.
        reason: Option<String>,
        /// Optional error data.
        data: Option<Value>,
    },
    /// A request did not receive an answer in time.
    #[error("ACP request `{method}` timed out after {seconds}s")]
    Timeout {
        /// Method that timed out.
        method: String,
        /// Timeout in seconds.
        seconds: u64,
    },
    /// A request was abandoned before it was answered.
    #[error("ACP request `{method}` was cancelled")]
    Cancelled {
        /// Method that was cancelled.
        method: String,
    },
    /// An agent `fs/*` request escaped the workspace.
    #[error("path {path} is outside the session workspace")]
    OutsideWorkspace {
        /// Requested path.
        path: String,
    },
    /// A feature is not supported by this agent or client.
    #[error("ACP does not support {feature}")]
    Unsupported {
        /// Feature that was requested.
        feature: String,
    },
}

/// One normalized event from an ACP client.
#[derive(Clone, Debug, PartialEq)]
pub enum AcpEvent {
    /// A `session/update` notification.
    SessionUpdate {
        /// The prompt generation the update follows.
        ///
        /// `0` means it arrived while no prompt was running. The bridge drops
        /// an update whose generation is not the running turn's, so a finished
        /// turn's late output never lands on the turn that follows it.
        generation: u64,
        /// Session the update belongs to.
        session_id: String,
        /// Parsed update.
        update: AcpUpdate,
        /// The update's `_meta`, where an agent puts what ACP has no field
        /// for.
        meta: Value,
    },
    /// The agent is asking the client to approve a tool call.
    PermissionRequest {
        /// JSON-RPC id to echo back with the decision.
        request_id: Value,
        /// Parsed permission request.
        request: AcpPermissionRequest,
        /// The prompt generation the reader saw when it read the request
        /// (`0` while no prompt runs). A Stop cancels every request of the
        /// generation it stopped, including one still queued here.
        generation: u64,
    },
    /// A notification this client does not normalize.
    Notification {
        /// Method name.
        method: String,
        /// Raw params.
        params: Value,
    },
    /// The agent's stdout closed.
    Closed {
        /// Human-readable reason.
        message: String,
        /// What the reader observed: the stdout ending (an EOF) or a failed
        /// read. A failed read is not the same death, and the bridge reports
        /// the kind it is given instead of assuming an EOF.
        kind: TransportCloseKind,
    },
    /// The agent process exited.
    Exited {
        /// Human-readable exit status.
        status: String,
        /// The tail of stderr at exit.
        stderr: String,
        /// Whether this client killed the agent itself (a timeout, a shutdown,
        /// a crash the daemon caused). A deliberate teardown is not an error to
        /// report on top of the failure that caused it.
        deliberate: bool,
    },
    /// A transport or protocol error.
    Error {
        /// What happened.
        message: String,
        /// Whether a retry is safe.
        retryable: bool,
    },
    /// The write transport died (a writer I/O error, or a teardown).
    ///
    /// Distinct from [`Self::Error`] because the daemon reports this same death
    /// once from the failed prompt write: the two are one row, while an
    /// unrelated diagnostic must never be mistaken for it.
    TransportClosed {
        /// What happened.
        message: String,
        /// Whether a retry is safe.
        retryable: bool,
        /// Which end of the transport failed.
        kind: TransportCloseKind,
    },
    /// The session is about to write a prompt.
    ///
    /// Queued through the reader's own event queue before the prompt frame is
    /// written, so the bridge knows that updates arriving from here on belong
    /// to a running turn (see [`Self::Settled`]). `generation` tags the turn:
    /// every update the reader publishes while it is the current generation
    /// belongs to it, and a settlement only closes the generation it names.
    PromptStarted {
        /// The prompt generation this turn is.
        generation: u64,
    },
    /// The events a prompt task produced for the turn it just finished.
    ///
    /// Queued through the reader's own event queue, so they are published
    /// behind every `session/update` the reader had already read. The prompt
    /// task and the bridge are two producers of one turn's stream; without
    /// this order a turn's last update could land after its completion and be
    /// applied to the turn that follows it. The bridge drops session updates
    /// after this until the next [`Self::PromptStarted`]: no turn is running
    /// then, so an update cannot belong to one.
    Settled {
        /// The prompt generation that settled.
        generation: u64,
        /// The turn's final events, in the order they must be applied.
        events: Vec<crate::HarnessEvent>,
    },
}

/// A reply, with the reader sequence number of the frame that carried it.
type Reply = Result<(u64, Value), AcpError>;

type PendingMap = Mutex<HashMap<String, oneshot::Sender<Reply>>>;

/// One full ACP v1 `configOptions` list, stamped with the reader sequence
/// number of the frame that carried it.
///
/// The agent answers `session/set_config_option` and announces changes with
/// `config_option_update`, each with the complete list. Comparing the stamps
/// applies them in the order the agent wrote them, whichever path a caller
/// sees first.
#[derive(Clone, Debug, PartialEq)]
pub struct AcpConfigSnapshot {
    /// The reader's sequence number for the frame.
    pub seq: u64,
    /// The `configOptions` array.
    pub config: Value,
}

/// What an agent last announced for one session, kept by the reader itself so
/// it does not depend on a turn that runs or an event that is delivered.
#[derive(Default)]
struct Announced {
    /// The newest `current_mode_update`.
    mode: Option<(u64, String)>,
    /// The newest option list.
    config: Option<AcpConfigSnapshot>,
    /// The newest list of slash commands.
    commands: Option<Vec<AcpCommand>>,
}

struct OutgoingFrame {
    /// The frame to write. `Null` is a flush barrier: the writer writes
    /// nothing and only acknowledges it, once every earlier frame is written.
    frame: Value,
    /// Signalled once the writer has tried to write the frame to the agent.
    ///
    /// The payload carries the writer's own I/O error when it could not write
    /// or flush the frame, so the caller can name what actually went wrong
    /// instead of a generic "the writer exited". A dropped sender (an aborted
    /// writer) is the same generic case.
    written: Option<oneshot::Sender<Result<(), String>>>,
}

/// Restore the event channel and remove pending work on cancellation too.
struct Replay<'a> {
    key: String,
    shared: &'a Arc<Shared>,
    receiver: Option<mpsc::Receiver<AcpEvent>>,
    kept: Vec<AcpEvent>,
    commands: Option<AcpEvent>,
}

impl Replay<'_> {
    fn keep(&mut self, session_id: &str, event: AcpEvent) {
        match &event {
            AcpEvent::SessionUpdate {
                update: AcpUpdate::AvailableCommands { .. },
                session_id: owner,
                ..
            } if owner == session_id => self.commands = Some(event),
            AcpEvent::SessionUpdate { .. } => {}
            _ => self.kept.push(event),
        }
    }
}

impl Drop for Replay<'_> {
    fn drop(&mut self) {
        lock(&self.shared.pending).remove(&self.key);
        lock(&self.shared.replays).remove(&self.key);
        if let Some(receiver) = self.receiver.take() {
            for event in self.kept.drain(..).chain(self.commands.take()) {
                publish(self.shared, event);
            }
            *lock(&self.shared.events_rx) = Some(receiver);
        }
    }
}

struct StartedCall {
    method: String,
    key: String,
    receiver: oneshot::Receiver<Reply>,
    shared: Arc<Shared>,
}

/// A `session/prompt` request that is on the wire and awaiting the agent.
///
/// The reply only resolves when the writer has flushed the frame, so a caller
/// that starts a cancel afterwards can never beat the prompt it cancels.
pub struct PendingPrompt {
    started: StartedCall,
    /// Whether this is Kiro's compaction request, which has no stop reason.
    compaction: bool,
}

impl PendingPrompt {
    /// Waits for the turn result.
    pub async fn wait(self) -> Result<AcpPromptResult, AcpError> {
        let (_, value) = self.started.wait(None).await?;
        if !self.compaction {
            return Ok(AcpPromptResult::from_value(&value));
        }
        if value.get("success").and_then(Value::as_bool) != Some(true) {
            return Err(AcpError::Rpc {
                code: -32_603,
                message: "The conversation could not be compacted.".into(),
                reason: None,
                data: None,
            });
        }
        Ok(AcpPromptResult {
            stop_reason: "end_turn".into(),
            raw: value,
            ..AcpPromptResult::default()
        })
    }

    /// The request's id, as [`id_key`] writes it.
    pub(crate) fn request_key(&self) -> &str {
        &self.started.key
    }
}

/// What one agent process left behind when it exited.
///
/// The reader can report the transport dead as soon as stdout closes, before
/// the supervisor has reaped the process and drained its stderr. A prompt
/// waiting on that death reads this report so its one failure row names the
/// exit and the agent's last words (and any rate-limit reset in them) instead
/// of the bare stdout-close notice.
#[derive(Clone, Debug)]
pub(crate) struct ExitReport {
    /// Human-readable exit status.
    pub status: String,
    /// The tail of stderr at exit.
    pub stderr: String,
}

struct Shared {
    config: AcpClientConfig,
    workspace: PathBuf,
    next_id: AtomicU64,
    pending: PendingMap,
    replays: Mutex<HashMap<String, (String, Arc<tokio::sync::Notify>)>>,
    stdin_tx: Mutex<Option<mpsc::Sender<OutgoingFrame>>>,
    /// What the reader published, in the order it read it.
    ///
    /// Unbounded on purpose: request resolution must never wait for the event
    /// consumer. With only the bounded channel, a slow consumer could fill it,
    /// park the reader inside a `session/update` send, and the supervisor's
    /// bounded exit wait would then abort a reader that had not yet read the
    /// reply sitting behind those updates. A forwarder task moves these into
    /// the session's bounded channel in the same order, so delivery can lag
    /// without ever blocking a reply.
    ///
    /// Ordinary events share one queue, in the reader's order. Every
    /// non-settlement event (a session update, an unknown notification and an
    /// unparseable frame's error alike) is counted against
    /// [`READER_QUEUE_MULTIPLE`] session queues: when that many are waiting, the
    /// newest is dropped rather than growing this queue. A settlement keeps its
    /// place on this queue but is never counted or dropped.
    reader_events: mpsc::UnboundedSender<(u64, AcpEvent)>,
    /// The reserved path: the events that decide what a request means or report
    /// the transport gone.
    ///
    /// A permission handshake, a transport close, stdout's close and the exit
    /// report are not updates, and they must not wait behind a flood of them.
    /// When the session channel is blocked or the update backlog is larger than
    /// one session queue, the forwarder gives one of these the next slot. A
    /// permission request is counted against [`RESERVED_QUEUE_CAPACITY`] so a
    /// flood of handshakes cannot grow the queue without limit; the terminal
    /// reports share this queue but are never counted or dropped.
    reader_control: mpsc::UnboundedSender<(u64, AcpEvent)>,
    /// The terminal reports: `TransportClosed`, `Closed` and `Exited`.
    ///
    /// Separate from [`Self::reader_control`] so a backlog of permission
    /// requests can never delay the report that says the agent is gone. They
    /// are naturally a handful per turn, so this queue is not bounded.
    reader_terminal: mpsc::UnboundedSender<(u64, AcpEvent)>,
    /// How many counted events are queued and not yet forwarded.
    queued_updates: Arc<AtomicUsize>,
    /// How many permission requests are queued and not yet forwarded.
    queued_permissions: Arc<AtomicUsize>,
    /// How many counted events were dropped because that bound was reached.
    dropped_updates: AtomicU64,
    /// How many permission requests were dropped because that bound was
    /// reached.
    dropped_permissions: AtomicU64,
    /// The arrival order every lane is merged by.
    ///
    /// The reader and the prompt/supervisor tasks publish from different tasks,
    /// so the two lanes have no shared order of their own. Assigning the number
    /// inside `publish` is what lets the forwarder deliver a permission request
    /// before an update that arrived after it while there is room, and still
    /// give a death the next slot under pressure.
    next_sequence: AtomicU64,
    /// How many events the reader has published, in order.
    ///
    /// The load path uses it to know when the forwarder has moved everything
    /// the replay produced into the bounded channel it drains, so none of the
    /// history is left behind to look like live output.
    reader_published: AtomicU64,
    /// How many published events the forwarder has moved on.
    forwarded: Arc<AtomicU64>,
    events_rx: Mutex<Option<mpsc::Receiver<AcpEvent>>>,
    /// The prompt generation the reader tags updates with.
    ///
    /// Advanced before a prompt frame is written; `0` while no prompt runs.
    prompt_generation: AtomicU64,
    /// fx can keep working after a turn. Record launches before the reader
    /// resolves the prompt, even when its updates are still queued.
    fx_subagents: AtomicBool,
    /// The sequence number of the last frame the reader parsed, in the order
    /// the agent wrote them. Replies and notifications share it.
    frame_seq: AtomicU64,
    /// What the agent announced, by session.
    announced: Mutex<HashMap<String, Announced>>,
    server: Mutex<Option<AcpServerInfo>>,
    stderr: StderrRing,
    pid: Option<u32>,
    shutting_down: AtomicBool,
    /// Whether the transport is dead, in a form the daemon's event pump can
    /// read without taking this client's session lock. Set as soon as the
    /// agent's stdin or stdout fails, so a pending prompt that fails because of
    /// it can see the transport is dead even before the process is reaped.
    health: TransportHealth,
    /// The process exit report, once the supervisor has reaped the agent and
    /// drained its stderr. `None` for a client over a test's pipe pair, which
    /// has no process to report.
    exit: Mutex<Option<ExitReport>>,
    exit_notify: tokio::sync::Notify,
    writer: Mutex<Option<tokio::task::JoinHandle<()>>>,
    reader: Mutex<Option<tokio::task::JoinHandle<()>>>,
    supervisor: Mutex<Option<tokio::task::JoinHandle<()>>>,
    /// A test's hold on a request between its closed check and registration.
    #[cfg(test)]
    registration_pause: Mutex<Option<Arc<RegistrationPause>>>,
}

/// Holds a request between its closed check and its pending registration.
///
/// A test uses this to close the transport inside that window: registration
/// must then reject the request instead of leaving a waiter no reader will ever
/// resolve.
#[cfg(test)]
#[derive(Default)]
struct RegistrationPause {
    reached: tokio::sync::Notify,
    resume: tokio::sync::Notify,
}

/// A running ACP agent.
#[derive(Clone)]
pub struct AcpClient {
    shared: Arc<Shared>,
}

impl AcpClient {
    /// Spawns an agent and returns a client that has not handshaken yet.
    ///
    /// Call [`initialize`](Self::initialize) before opening a session. The
    /// adapter uses the two-step form so a failed handshake can fall back to a
    /// different transport without leaving a process behind.
    pub fn spawn(config: AcpClientConfig) -> Result<Self, AcpError> {
        if !config.workspace.is_dir() {
            return Err(AcpError::Spawn {
                program: config.program.display().to_string(),
                message: format!(
                    "workspace {} is not a directory",
                    config.workspace.display()
                ),
            });
        }
        let workspace =
            std::fs::canonicalize(&config.workspace).unwrap_or_else(|_| config.workspace.clone());
        let scrubbed: Vec<&str> = config.scrubbed_env.iter().map(String::as_str).collect();

        let mut child = spawn_agent(
            &config.program,
            &config.args,
            &workspace,
            &config.env,
            &scrubbed,
        )
        .map_err(|error| AcpError::Spawn {
            program: config.program.display().to_string(),
            message: error.to_string(),
        })?;
        let pid = child.id().ok_or_else(|| AcpError::Spawn {
            program: config.program.display().to_string(),
            message: "the agent exited before it reported a process id".into(),
        })?;

        let (Some(stdin), Some(stdout), Some(stderr)) =
            (child.stdin.take(), child.stdout.take(), child.stderr.take())
        else {
            signal_group(pid, GroupSignal::Kill);
            return Err(AcpError::Spawn {
                program: config.program.display().to_string(),
                message: "the agent was spawned without piped stdio".into(),
            });
        };

        let stderr_ring = StderrRing::hiding(config.hidden.clone());
        let stderr_task = spawn_stderr_reader(stderr, stderr_ring.clone());

        let client = Self::start(config, workspace, stdout, stdin, Some(&child), stderr_ring);
        {
            let shared = client.shared.clone();
            let supervisor = tokio::spawn(async move {
                let status = child.wait().await;
                // A flag that was already set when the process was reaped means
                // this client ended it on purpose (a write deadline, a
                // shutdown): that exit is not a second failure to report.
                let deliberate = shared.shutting_down.swap(true, Ordering::SeqCst);
                // The agent's last reply can still be in the pipe when it is
                // reaped: a real peer writes a newline-terminated answer and
                // exits at once. The reader owns the order, so give it the
                // drain window before failing anything, or a request the agent
                // answered would be settled with the exit error. A grandchild
                // may hold the pipe open, so the wait is bounded.
                let reader = lock(&shared.reader).take();
                let (_, _) = tokio::join!(
                    async {
                        if let Some(mut reader) = reader
                            && tokio::time::timeout(STDERR_DRAIN_GRACE, &mut reader)
                                .await
                                .is_err()
                        {
                            // A grandchild is holding the pipe open: nothing
                            // more can arrive inside the window, and the task
                            // would otherwise outlive the agent it belongs to.
                            reader.abort();
                        }
                    },
                    // The agent's last diagnostic can still be in the pipe when
                    // the notable events are sent: let the reader drain it
                    // before the exit report is built, so the one failure row a
                    // waiting prompt publishes carries it. Bounded for the same
                    // reason as above.
                    tokio::time::timeout(STDERR_DRAIN_GRACE, stderr_task),
                );
                shared.health.close_with(TransportCloseKind::Exit);
                // Only requests the drain did not answer are failed now; the
                // reader removed every reply it read from the pending map.
                fail_pending(
                    &shared,
                    AcpError::Closed {
                        message: "the ACP agent exited".into(),
                        kind: TransportCloseKind::Exit,
                    },
                );
                let (status_text, stderr_tail) = match status {
                    Ok(status) => (status.to_string(), shared.stderr.snapshot()),
                    Err(error) => (
                        format!("failed to wait for the agent: {error}"),
                        shared.stderr.snapshot(),
                    ),
                };
                *lock(&shared.exit) = Some(ExitReport {
                    status: status_text.clone(),
                    stderr: stderr_tail.clone(),
                });
                shared.exit_notify.notify_waiters();
                publish(
                    &shared,
                    AcpEvent::Exited {
                        status: status_text,
                        stderr: stderr_tail,
                        deliberate,
                    },
                );
            });
            *lock(&client.shared.supervisor) = Some(supervisor);
        }
        Ok(client)
    }

    /// Builds a client over an arbitrary reader/writer pair.
    ///
    /// This is what the in-process fake agent uses: a duplex pipe pair behaves
    /// exactly like the child's stdin/stdout, without spawning a process.
    fn start<W, R>(
        config: AcpClientConfig,
        workspace: PathBuf,
        stdout: R,
        stdin: W,
        process: Option<&crate::agent_process::Child>,
        stderr: StderrRing,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let pid = process.and_then(|child| child.id());
        let workload = process.map(|child| child.workload()).unwrap_or_default();
        let (events_tx, events_rx) = mpsc::channel(config.event_capacity.max(16));
        let (reader_events, mut reader_events_rx) = mpsc::unbounded_channel::<(u64, AcpEvent)>();
        let (reader_control, mut reader_control_rx) = mpsc::unbounded_channel::<(u64, AcpEvent)>();
        let (reader_terminal, mut reader_terminal_rx) =
            mpsc::unbounded_channel::<(u64, AcpEvent)>();
        // One task owns the bounded channel: the reader only queues here, so a
        // slow consumer can never stop it from reading (and resolving) the
        // agent's replies. The counted lanes are bounded in `publish`; the
        // forwarder gives each one back as it moves on, so a stalled consumer
        // drops events instead of growing memory.
        //
        // Every event carries the sequence `publish` assigned it. The three
        // lanes are merged by that number while there is room, so a permission
        // handshake that arrived before an update is not overtaken, and a close
        // never arrives before the words read ahead of it. Under pressure (the
        // session channel is full, or more than one session queue of counted
        // events is waiting) a reserved event or a terminal report goes next: a
        // flood of updates can then never hide the event that decides what a
        // request means or that the agent is gone. A terminal report also
        // outranks a queued permission request, because a permission backlog
        // must not delay an exit.
        let relay = events_tx.clone();
        let session_capacity = config.event_capacity.max(16);
        let forwarded = Arc::new(AtomicU64::new(0));
        let forwarded_count = Arc::clone(&forwarded);
        let queued = Arc::new(AtomicUsize::new(0));
        let queued_count = Arc::clone(&queued);
        let permissions = Arc::new(AtomicUsize::new(0));
        let permission_count = Arc::clone(&permissions);
        tokio::spawn(async move {
            let mut ordinary_open = true;
            let mut control_open = true;
            let mut terminal_open = true;
            let mut ordinary_slot: Option<(u64, AcpEvent)> = None;
            let mut control_slot: Option<(u64, AcpEvent)> = None;
            let mut terminal_slot: Option<(u64, AcpEvent)> = None;
            loop {
                // Fill every slot without blocking, so the choice below can see
                // what each lane has waiting and merge by arrival order.
                if ordinary_slot.is_none() && ordinary_open {
                    match reader_events_rx.try_recv() {
                        Ok(event) => {
                            if is_counted_event(&event.1) {
                                queued_count.fetch_sub(1, Ordering::SeqCst);
                            }
                            ordinary_slot = Some(event);
                        }
                        Err(mpsc::error::TryRecvError::Empty) => {}
                        Err(mpsc::error::TryRecvError::Disconnected) => ordinary_open = false,
                    }
                }
                if control_slot.is_none() && control_open {
                    match reader_control_rx.try_recv() {
                        Ok(event) => {
                            permission_count.fetch_sub(1, Ordering::SeqCst);
                            control_slot = Some(event);
                        }
                        Err(mpsc::error::TryRecvError::Empty) => {}
                        Err(mpsc::error::TryRecvError::Disconnected) => control_open = false,
                    }
                }
                if terminal_slot.is_none() && terminal_open {
                    match reader_terminal_rx.try_recv() {
                        Ok(event) => terminal_slot = Some(event),
                        Err(mpsc::error::TryRecvError::Empty) => {}
                        Err(mpsc::error::TryRecvError::Disconnected) => terminal_open = false,
                    }
                }
                let reserved_first = relay.capacity() == 0
                    || queued_count.load(Ordering::SeqCst) >= session_capacity;
                let event = if reserved_first {
                    // Under pressure the reserved lanes go next. A death first,
                    // then a handshake: the agent is gone, so an answer can no
                    // longer decide anything.
                    terminal_slot
                        .take()
                        .or_else(|| control_slot.take())
                        .or_else(|| ordinary_slot.take())
                } else {
                    // There is room: deliver in arrival order. A terminal
                    // report still outranks a queued permission request (the
                    // handshake it would answer can no longer be answered), but
                    // it keeps its place against ordinary output, and a
                    // permission request keeps its place against both while its
                    // sequence is earlier.
                    match (&ordinary_slot, &control_slot, &terminal_slot) {
                        (Some(ordinary), Some(control), Some(terminal)) => {
                            if ordinary.0 < terminal.0 {
                                if control.0 < ordinary.0 {
                                    control_slot.take()
                                } else {
                                    ordinary_slot.take()
                                }
                            } else {
                                terminal_slot.take()
                            }
                        }
                        (Some(ordinary), Some(control), None) => {
                            if control.0 < ordinary.0 {
                                control_slot.take()
                            } else {
                                ordinary_slot.take()
                            }
                        }
                        (Some(ordinary), None, Some(terminal)) => {
                            if ordinary.0 < terminal.0 {
                                ordinary_slot.take()
                            } else {
                                terminal_slot.take()
                            }
                        }
                        (Some(_), None, None) => ordinary_slot.take(),
                        (None, Some(_), Some(_)) => terminal_slot.take(),
                        (None, Some(_), None) => control_slot.take(),
                        (None, None, Some(_)) => terminal_slot.take(),
                        (None, None, None) => None,
                    }
                };
                let Some(event) = event else {
                    if !ordinary_open && !control_open && !terminal_open {
                        break;
                    }
                    tokio::select! {
                        biased;
                        event = reader_terminal_rx.recv(), if terminal_open => match event {
                            Some(event) => terminal_slot = Some(event),
                            None => terminal_open = false,
                        },
                        event = reader_control_rx.recv(), if control_open => match event {
                            Some(event) => {
                                permission_count.fetch_sub(1, Ordering::SeqCst);
                                control_slot = Some(event);
                            }
                            None => control_open = false,
                        },
                        event = reader_events_rx.recv(), if ordinary_open => match event {
                            Some(event) => {
                                if is_counted_event(&event.1) {
                                    queued_count.fetch_sub(1, Ordering::SeqCst);
                                }
                                ordinary_slot = Some(event);
                            }
                            None => ordinary_open = false,
                        },
                    }
                    continue;
                };
                if relay.send(event.1).await.is_err() {
                    break;
                }
                forwarded_count.fetch_add(1, Ordering::SeqCst);
            }
        });
        let (stdin_tx, stdin_rx) = mpsc::channel(FRAME_CHANNEL_CAPACITY);
        let shared = Arc::new(Shared {
            config,
            workspace,
            next_id: AtomicU64::new(1),
            pending: Mutex::new(HashMap::new()),
            replays: Mutex::default(),
            stdin_tx: Mutex::new(Some(stdin_tx)),
            reader_events,
            reader_control,
            reader_terminal,
            queued_updates: queued,
            queued_permissions: permissions,
            dropped_updates: AtomicU64::new(0),
            dropped_permissions: AtomicU64::new(0),
            next_sequence: AtomicU64::new(0),
            reader_published: AtomicU64::new(0),
            forwarded,
            events_rx: Mutex::new(Some(events_rx)),
            prompt_generation: AtomicU64::new(0),
            fx_subagents: AtomicBool::new(false),
            frame_seq: AtomicU64::new(0),
            announced: Mutex::new(HashMap::new()),
            server: Mutex::new(None),
            stderr,
            pid,
            shutting_down: AtomicBool::new(false),
            health: TransportHealth::new(),
            exit: Mutex::new(None),
            exit_notify: tokio::sync::Notify::new(),
            writer: Mutex::new(None),
            reader: Mutex::new(None),
            supervisor: Mutex::new(None),
            #[cfg(test)]
            registration_pause: Mutex::new(None),
        });

        let writer = spawn_writer(stdin, stdin_rx, shared.clone());
        let reader = spawn_reader(
            crate::worker_lines::Lines::protocol(stdout, workload),
            shared.clone(),
        );
        *lock(&shared.writer) = Some(writer);
        *lock(&shared.reader) = Some(reader);

        Self { shared }
    }

    /// Builds a client over a test's pipe pair without spawning a process.
    #[cfg(test)]
    pub(crate) fn start_for_test<R, W>(config: AcpClientConfig, stdout: R, stdin: W) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let workspace = config.workspace.clone();
        Self::start(config, workspace, stdout, stdin, None, StderrRing::new())
    }

    /// Builds a client over a test's pipe pair with a stderr ring the test owns.
    ///
    /// A test writes into the ring the way a spawned agent's stderr reader
    /// would, so a failure path can be proven to keep the agent's last words.
    #[cfg(test)]
    pub(crate) fn start_for_test_with_stderr<R, W>(
        config: AcpClientConfig,
        stdout: R,
        stdin: W,
        stderr: StderrRing,
    ) -> Self
    where
        R: AsyncRead + Unpin + Send + 'static,
        W: AsyncWrite + Unpin + Send + 'static,
    {
        let workspace = config.workspace.clone();
        Self::start(config, workspace, stdout, stdin, None, stderr)
    }

    /// Performs the `initialize` handshake and returns the agent's reply.
    pub async fn initialize(&self) -> Result<AcpServerInfo, AcpError> {
        let mut params = json!({
            "protocolVersion": ACP_PROTOCOL_VERSION,
            "clientCapabilities": {
                "fs": {
                    "readTextFile": self.shared.config.fs_read,
                    "writeTextFile": self.shared.config.fs_write,
                },
                "terminal": false,
            },
            "clientInfo": {
                "name": self.shared.config.client_name,
                "version": self.shared.config.client_version,
            },
        });
        if let Some(meta) = self.vendor().client_meta() {
            params["clientCapabilities"]["_meta"] = meta;
        }
        let result = self
            .call("initialize", params, Some(INITIALIZE_TIMEOUT))
            .await?;
        let info = AcpServerInfo::from_value(&result);
        *lock(&self.shared.server) = Some(info.clone());
        Ok(info)
    }

    /// The agent this client talks to, when rein supports it by name.
    pub(crate) fn vendor(&self) -> super::AcpVendor {
        self.shared.config.vendor
    }

    /// A Stop owns cleanup for every launch since the last session close.
    pub(crate) fn take_fx_subagents(&self) -> bool {
        self.shared.fx_subagents.swap(false, Ordering::SeqCst)
    }

    /// The handshake reply, once [`initialize`](Self::initialize) succeeded.
    pub fn server_info(&self) -> Option<AcpServerInfo> {
        lock(&self.shared.server).clone()
    }

    /// The negotiated capability block.
    pub fn capabilities(&self) -> AgentCapabilities {
        self.server_info()
            .map(|info| info.capabilities)
            .unwrap_or_default()
    }

    /// Takes the event receiver. A client has exactly one consumer.
    pub fn take_events(&self) -> Option<mpsc::Receiver<AcpEvent>> {
        lock(&self.shared.events_rx).take()
    }

    /// Queues `event` behind every frame the reader has already read.
    ///
    /// The reader sends a frame's events before it resolves that frame's
    /// reply, so an event queued here after the reply was observed is behind
    /// every update the turn produced before it. The prompt task uses this to
    /// publish its turn's settlement without overtaking the turn's own
    /// updates.
    pub(crate) fn queue_behind_reader(&self, event: AcpEvent) -> bool {
        publish(&self.shared, event)
    }

    /// Starts a new prompt generation and returns it.
    ///
    /// Called before the prompt frame is written: every `session/update` the
    /// reader publishes from then on is tagged with this generation, and the
    /// bridge only applies the updates that belong to the running prompt.
    pub(crate) fn begin_prompt(&self) -> u64 {
        self.shared.prompt_generation.fetch_add(1, Ordering::SeqCst) + 1
    }

    /// The prompt generation the reader tags frames with now.
    pub(crate) fn prompt_generation(&self) -> u64 {
        self.shared.prompt_generation.load(Ordering::SeqCst)
    }

    /// Opens a new session and returns its models, modes and id.
    pub async fn new_session(
        &self,
        cwd: &Path,
        mcp_servers: &[super::protocol::AcpMcpServer],
    ) -> Result<AcpSessionInfo, AcpError> {
        self.new_session_with(cwd, mcp_servers, &Map::new()).await
    }

    /// [`Self::new_session`] with extra parameters (an instruction block the
    /// agent advertised a field for, ADR-244). They never replace `cwd` or
    /// `mcpServers`.
    pub async fn new_session_with(
        &self,
        cwd: &Path,
        mcp_servers: &[super::protocol::AcpMcpServer],
        extra: &Map<String, Value>,
    ) -> Result<AcpSessionInfo, AcpError> {
        let params = with_extra(
            json!({
                "cwd": cwd.display().to_string(),
                "mcpServers": mcp_servers.iter().map(|server| server.to_json()).collect::<Vec<_>>(),
            }),
            extra,
        );
        let (seq, result) = self
            .call_sequenced("session/new", params, Some(SESSION_TIMEOUT))
            .await?;
        let mut info = AcpSessionInfo::from_value(&result, "");
        info.config_seq = opening_config_seq(&result, seq);
        info.opened_seq = seq;
        if info.session_id.is_empty() {
            return Err(AcpError::Protocol {
                message: "session/new returned no sessionId".into(),
            });
        }
        self.keep_announcements(&info.session_id);
        Ok(info)
    }

    /// Loads an existing session (`session/load`).
    ///
    /// The agent replays the conversation as `session/update` notifications
    /// before it answers. That history belongs to turns the thread already
    /// shows, so it is consumed here instead of queued for the new session:
    /// the event channel is bounded, and a long conversation would fill it and
    /// leave the reader unable to deliver the reply at all.
    pub async fn load_session(
        &self,
        session_id: &str,
        cwd: &Path,
        mcp_servers: &[super::protocol::AcpMcpServer],
    ) -> Result<AcpSessionInfo, AcpError> {
        self.load_session_with(session_id, cwd, mcp_servers, &Map::new())
            .await
    }

    /// [`Self::load_session`] with extra parameters, as
    /// [`Self::new_session_with`].
    pub async fn load_session_with(
        &self,
        session_id: &str,
        cwd: &Path,
        mcp_servers: &[super::protocol::AcpMcpServer],
        extra: &Map<String, Value>,
    ) -> Result<AcpSessionInfo, AcpError> {
        let params = with_extra(
            json!({
                "sessionId": session_id,
                "cwd": cwd.display().to_string(),
                "mcpServers": mcp_servers.iter().map(|server| server.to_json()).collect::<Vec<_>>(),
            }),
            extra,
        );
        let (seq, result) = self
            .call_consuming_replay("session/load", session_id, params)
            .await?;
        let mut info = AcpSessionInfo::from_value(&result, session_id);
        info.config_seq = opening_config_seq(&result, seq);
        info.opened_seq = seq;
        self.keep_announcements(&info.session_id);
        Ok(info)
    }

    /// Runs one session call while discarding the history it replays.
    ///
    /// `session/load` streams the old conversation between the request and the
    /// reply. Nothing consumes the event stream yet at startup, so this drains
    /// it alongside the call. Only `session/update` frames are dropped: a death
    /// report, a permission hand or an error that arrives meanwhile is handed
    /// back to the stream once the call settles. So is the session's last list
    /// of slash commands, which is not part of its history.
    async fn call_consuming_replay(
        &self,
        method: &'static str,
        session_id: &str,
        params: Value,
    ) -> Result<(u64, Value), AcpError> {
        // Observe matching updates at the reader even if the bridge already
        // owns the receiver. Neither unrelated traffic nor a backed-up queue
        // can extend this deadline.
        let started = self.begin_call(method, params, false).await?;
        let progress = Arc::new(tokio::sync::Notify::new());
        lock(&self.shared.replays).insert(
            started.key.clone(),
            (session_id.to_owned(), progress.clone()),
        );
        let mut replay = Replay {
            key: started.key.clone(),
            shared: &self.shared,
            receiver: lock(&self.shared.events_rx).take(),
            kept: Vec::new(),
            commands: None,
        };
        let mut call = std::pin::pin!(started.wait(None));
        let ceiling = tokio::time::Instant::now() + REPLAY_CEILING;
        let mut idle = tokio::time::Instant::now() + SESSION_TIMEOUT;
        let result = loop {
            tokio::select! {
                biased;
                result = &mut call => break result,
                _ = tokio::time::sleep_until(ceiling.min(idle)) => {
                    let limit = if ceiling <= idle { REPLAY_CEILING } else { SESSION_TIMEOUT };
                    break Err(AcpError::Timeout {
                        method: method.to_owned(),
                        seconds: limit.as_secs(),
                    });
                }
                _ = progress.notified() => {
                    idle = tokio::time::Instant::now() + SESSION_TIMEOUT;
                }
                event = async {
                    match replay.receiver.as_mut() {
                        Some(rx) => rx.recv().await,
                        None => std::future::pending().await,
                    }
                } => match event {
                    Some(event) => replay.keep(session_id, event),
                    None => replay.receiver = None,
                }
            }
        };
        if replay.receiver.is_some() {
            // The reader queues the last replayed frames before it resolves
            // the reply, so some history can still sit in the channel once the
            // call settles. Drain it now, or it would surface as output of the
            // next turn. The forwarder may not have moved the tail in yet, so
            // wait, bounded, until everything the reader had published by the
            // reply has arrived here, draining as it does.
            let target = self.shared.reader_published.load(Ordering::SeqCst);
            let deadline = tokio::time::Instant::now() + STDERR_DRAIN_GRACE;
            loop {
                loop {
                    match replay
                        .receiver
                        .as_mut()
                        .expect("draining replay")
                        .try_recv()
                    {
                        Ok(event) => replay.keep(session_id, event),
                        Err(mpsc::error::TryRecvError::Empty) => break,
                        Err(mpsc::error::TryRecvError::Disconnected) => break,
                    }
                }
                if self.shared.forwarded.load(Ordering::SeqCst) >= target
                    || tokio::time::Instant::now() >= deadline
                {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(1)).await;
            }
        }
        result
    }

    /// Continues a stored session without replaying it (`session/resume`).
    ///
    /// `session/resume` is its own capability: an agent that advertises only
    /// `resume` has no `session/load`, so callers must check
    /// [`AgentCapabilities::supports_resume`] before choosing this method.
    pub async fn resume_session(
        &self,
        session_id: &str,
        cwd: &Path,
        mcp_servers: &[super::protocol::AcpMcpServer],
    ) -> Result<AcpSessionInfo, AcpError> {
        self.resume_session_with(session_id, cwd, mcp_servers, &Map::new())
            .await
    }

    /// [`Self::resume_session`] with extra parameters, as
    /// [`Self::new_session_with`].
    pub async fn resume_session_with(
        &self,
        session_id: &str,
        cwd: &Path,
        mcp_servers: &[super::protocol::AcpMcpServer],
        extra: &Map<String, Value>,
    ) -> Result<AcpSessionInfo, AcpError> {
        let params = with_extra(
            json!({
                "sessionId": session_id,
                "cwd": cwd.display().to_string(),
                "mcpServers": mcp_servers.iter().map(|server| server.to_json()).collect::<Vec<_>>(),
            }),
            extra,
        );
        let (seq, result) = self
            .call_sequenced("session/resume", params, Some(SESSION_TIMEOUT))
            .await?;
        let mut info = AcpSessionInfo::from_value(&result, session_id);
        info.config_seq = opening_config_seq(&result, seq);
        info.opened_seq = seq;
        self.keep_announcements(&info.session_id);
        Ok(info)
    }

    /// Sends one prompt and waits for the agent's turn result.
    pub async fn prompt(
        &self,
        session_id: &str,
        content: &[PromptContent],
    ) -> Result<AcpPromptResult, AcpError> {
        self.start_prompt(session_id, content).await?.wait().await
    }

    /// Writes one prompt and returns a handle that waits for the turn result.
    ///
    /// This function only resolves after the agent's stdin has flushed the
    /// `session/prompt` frame, which is what makes a later
    /// [`cancel`](Self::cancel) ordered after the prompt it cancels.
    pub async fn start_prompt(
        &self,
        session_id: &str,
        content: &[PromptContent],
    ) -> Result<PendingPrompt, AcpError> {
        self.start_prompt_with(session_id, content, None).await
    }

    /// [`Self::start_prompt`] with the prompt's `_meta`.
    pub(crate) async fn start_prompt_with(
        &self,
        session_id: &str,
        content: &[PromptContent],
        meta: Option<Value>,
    ) -> Result<PendingPrompt, AcpError> {
        let mut params = json!({
            "sessionId": session_id,
            "prompt": content.iter().map(PromptContent::to_json).collect::<Vec<_>>(),
        });
        if let Some(meta) = meta {
            params["_meta"] = meta;
        }
        let started = self.begin_call("session/prompt", params, true).await?;
        Ok(PendingPrompt {
            started,
            compaction: false,
        })
    }

    /// Starts Kiro's own compaction, which stands in for a `/compact` prompt.
    pub(crate) async fn start_kiro_compaction(
        &self,
        session_id: &str,
    ) -> Result<PendingPrompt, AcpError> {
        let started = self
            .begin_call(
                super::kiro::COMPACT_METHOD,
                json!({"sessionId": session_id}),
                true,
            )
            .await?;
        Ok(PendingPrompt {
            started,
            compaction: true,
        })
    }

    /// Queues `message` for the running Kiro turn and returns Kiro's id for
    /// it, or `None` when Kiro did not queue it.
    pub(crate) async fn steer_kiro(
        &self,
        session_id: &str,
        message: &str,
    ) -> Result<Option<String>, AcpError> {
        let reply = self
            .call(
                super::kiro::STEER_METHOD,
                json!({"sessionId": session_id, "message": message}),
                Some(STEER_TIMEOUT),
            )
            .await?;
        Ok(super::kiro::queued_steer(&reply).map(str::to_owned))
    }

    /// Asks the agent to cancel the running turn (`session/cancel`).
    pub async fn cancel(&self, session_id: &str) -> Result<(), AcpError> {
        self.notify("session/cancel", json!({"sessionId": session_id}))
            .await
    }

    /// Switches the session model (`session/set_model`).
    pub async fn set_model(&self, session_id: &str, model_id: &str) -> Result<(), AcpError> {
        self.call(
            "session/set_model",
            json!({"sessionId": session_id, "modelId": model_id}),
            Some(SESSION_TIMEOUT),
        )
        .await
        .map(|_| ())
    }

    /// Switches the session mode (`session/set_mode`).
    pub async fn set_mode(&self, session_id: &str, mode_id: &str) -> Result<(), AcpError> {
        self.set_mode_sequenced(session_id, mode_id)
            .await
            .map(|_| ())
    }

    /// [`Self::set_mode`], returning the reply frame's sequence number.
    pub(crate) async fn set_mode_sequenced(
        &self,
        session_id: &str,
        mode_id: &str,
    ) -> Result<u64, AcpError> {
        self.call_sequenced(
            "session/set_mode",
            json!({"sessionId": session_id, "modeId": mode_id}),
            Some(SESSION_TIMEOUT),
        )
        .await
        .map(|(seq, _)| seq)
    }

    /// Selects one ACP v1 session config option (`session/set_config_option`).
    ///
    /// Agents that advertise models or modes through `configOptions` expect
    /// this method instead of the legacy `session/set_model` and
    /// `session/set_mode`.
    ///
    /// Returns the reply's `configOptions` with the reply frame's sequence
    /// number: per ACP v1 the agent answers with the full updated option list,
    /// which can change other options (a model switch often changes the
    /// thought-level values). `None` when the reply carries no list.
    pub async fn set_config_option(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<Option<AcpConfigSnapshot>, AcpError> {
        self.set_config_option_sequenced(session_id, config_id, value)
            .await
            .map(|(_, config)| config)
    }

    /// [`Self::set_config_option`], returning the reply frame's sequence
    /// number also when the reply carries no list.
    pub(crate) async fn set_config_option_sequenced(
        &self,
        session_id: &str,
        config_id: &str,
        value: &str,
    ) -> Result<(u64, Option<AcpConfigSnapshot>), AcpError> {
        let (seq, result) = self
            .call_sequenced(
                "session/set_config_option",
                json!({"sessionId": session_id, "configId": config_id, "value": value}),
                Some(SESSION_TIMEOUT),
            )
            .await?;
        let config = field(&result, &["configOptions", "config_options"])
            .filter(|config| config.is_array())
            .map(|config| AcpConfigSnapshot {
                seq,
                config: config.clone(),
            });
        // A model or effort reply can also change the permission level while
        // a turn is live. Keep it visible to the guard, without overwriting an
        // announcement the reader already received after this reply.
        if let Some(reply) = &config
            && let Some(session) = lock(&self.shared.announced).get_mut(session_id)
            && session.config.as_ref().is_none_or(|known| known.seq < seq)
        {
            session.config = Some(reply.clone());
        }
        Ok((seq, config))
    }

    /// The newest mode the agent announced for a session, with the sequence
    /// number of the frame that named it. Agents whose mode controls their
    /// permissions may announce it through either ACP interface, even when
    /// the adapter writes the level with `session/set_mode`.
    pub(crate) fn announced_mode(
        &self,
        session_id: &str,
        config_id: Option<&str>,
        mode_updates: bool,
    ) -> Option<(u64, String)> {
        let announced = lock(&self.shared.announced);
        let session = announced.get(session_id)?;
        let listed = session.config.as_ref().and_then(|list| {
            let option = match config_id {
                Some(id) => super::vendor::option(&list.config, id)?,
                None if mode_updates => super::protocol::mode_option(&list.config)?,
                None => return None,
            };
            let mode = string_field(option, &["currentValue", "current_value"])?;
            Some((list.seq, mode))
        });
        listed
            .into_iter()
            .chain(session.mode.clone().filter(|_| mode_updates))
            .max_by_key(|(seq, _)| *seq)
    }

    /// The newest slash commands the agent announced for a session.
    pub(crate) fn announced_commands(&self, session_id: &str) -> Option<Vec<AcpCommand>> {
        lock(&self.shared.announced)
            .get(session_id)?
            .commands
            .clone()
    }

    /// The newest option list from a session update or option write, if any.
    pub fn latest_config_update(&self, session_id: &str) -> Option<AcpConfigSnapshot> {
        lock(&self.shared.announced).get(session_id)?.config.clone()
    }

    /// The sequence number of the last frame read. What the agent announces
    /// from now on has a higher one.
    pub(crate) fn last_frame_seq(&self) -> u64 {
        self.shared.frame_seq.load(Ordering::SeqCst)
    }

    /// Makes room for a session rein opened, whatever number of its own
    /// sessions the agent announces things for.
    fn keep_announcements(&self, session_id: &str) {
        lock(&self.shared.announced)
            .entry(session_id.to_owned())
            .or_default();
    }

    /// Closes the session (`session/close`).
    pub async fn close_session(&self, session_id: &str) -> Result<(), AcpError> {
        self.call(
            "session/close",
            json!({"sessionId": session_id}),
            Some(Duration::from_secs(5)),
        )
        .await?;
        if self.vendor() == super::AcpVendor::Fx {
            // A later resume may omit configOptions and announce them in a
            // notification instead. Only the reopened session can confirm them,
            // and the mode the closed one was in is not the reopened one's.
            if let Some(session) = lock(&self.shared.announced).get_mut(session_id) {
                session.config = None;
                session.mode = None;
            }
        }
        Ok(())
    }

    /// Answers a `session/request_permission` request.
    ///
    /// `option_id` is the agent's own option id (`allow`, `deny`, ...). Passing
    /// `None` sends the ACP `cancelled` outcome.
    pub async fn respond_permission(
        &self,
        request_id: &Value,
        option_id: Option<&str>,
    ) -> Result<(), AcpError> {
        let result = match option_id {
            Some(option_id) => json!({
                "outcome": {"outcome": "selected", "optionId": option_id}
            }),
            None => json!({"outcome": {"outcome": "cancelled"}}),
        };
        self.send_frame(
            json!({
                "jsonrpc": JSONRPC_VERSION,
                "id": request_id,
                "result": result,
            }),
            "session/request_permission",
        )
        .await
    }

    /// Answers each of `request_ids` (open `session/request_permission`
    /// requests) with the `cancelled` outcome. `request_ids` may be empty: a
    /// shutdown still flushes what was queued before.
    ///
    /// Queuing all of them shares one deadline ([`CANCEL_ANSWER_GRACE`]): a
    /// writer queue that stays full that long means the agent stopped reading,
    /// so the transport is torn down (as any frame that cannot be queued does)
    /// rather than holding a Stop or a shutdown for a write timeout per
    /// answer. With `flush`, it also waits, within the same deadline, until
    /// the writer has written them and every frame queued before them: a
    /// shutdown closes the agent's stdin right after, which would lose an
    /// answer still queued. A Stop does not wait: the `session/cancel` it
    /// sends next goes through the same writer, so it cannot overtake them.
    pub async fn cancel_permissions(
        &self,
        request_ids: &[Value],
        flush: bool,
    ) -> Result<(), AcpError> {
        const METHOD: &str = "session/request_permission";
        let deadline = tokio::time::Instant::now() + CANCEL_ANSWER_GRACE;
        for request_id in request_ids {
            let frame = json!({
                "jsonrpc": JSONRPC_VERSION,
                "id": request_id,
                "result": {"outcome": {"outcome": "cancelled"}},
            });
            let outgoing = OutgoingFrame {
                frame,
                written: None,
            };
            // A closed or torn-down writer takes no later frame either.
            self.send_outgoing_by(outgoing, METHOD, deadline, CANCEL_ANSWER_GRACE)
                .await?;
        }
        if flush {
            self.flush_writes_by(deadline).await?;
        }
        Ok(())
    }

    /// Waits until the writer has written every frame queued so far, or until
    /// `deadline`; a writer still stuck then is torn down, so nothing it held
    /// is written to the agent later.
    ///
    /// A shutdown needs this before it closes the agent's stdin: an answer a
    /// settled turn queued just before (a `cancelled` permission answer the
    /// daemon sent when the turn ended) must reach the agent first.
    async fn flush_writes_by(&self, deadline: tokio::time::Instant) -> Result<(), AcpError> {
        const METHOD: &str = "write flush";
        let (written_tx, written_rx) = oneshot::channel();
        // A barrier: the writer acknowledges it without writing anything, and
        // it only reaches it after every frame queued before it.
        let barrier = OutgoingFrame {
            frame: Value::Null,
            written: Some(written_tx),
        };
        self.send_outgoing_by(barrier, METHOD, deadline, CANCEL_ANSWER_GRACE)
            .await?;
        match tokio::time::timeout_at(deadline, written_rx).await {
            Ok(Ok(Ok(()))) => Ok(()),
            Ok(Ok(Err(detail))) => Err(AcpError::Closed {
                message: format!("the ACP writer failed before it caught up: {detail}"),
                kind: TransportCloseKind::Write,
            }),
            Ok(Err(_)) => Err(AcpError::Closed {
                message: "the ACP writer exited before it caught up".into(),
                kind: TransportCloseKind::Write,
            }),
            Err(_) => {
                teardown_transport(&self.shared, "the ACP agent stopped reading frames".into());
                Err(AcpError::Timeout {
                    method: METHOD.to_owned(),
                    seconds: CANCEL_ANSWER_GRACE.as_secs(),
                })
            }
        }
    }

    /// The child's process id, when this client owns a process.
    pub fn pid(&self) -> Option<u32> {
        self.shared.pid
    }

    /// The tail of the agent's stderr.
    pub fn stderr_tail(&self) -> String {
        self.shared.stderr.snapshot()
    }

    /// Whether a supervisor task owns a real child process.
    ///
    /// Only a supervised client produces an exit report; a client over a
    /// test's pipe pair has no process to wait for.
    pub(crate) fn is_supervised(&self) -> bool {
        self.shared.pid.is_some()
    }

    /// The process exit report, once the supervisor has reaped the agent.
    pub(crate) fn exit_report(&self) -> Option<ExitReport> {
        lock(&self.shared.exit).clone()
    }

    /// Waits up to `timeout` for the process exit report.
    ///
    /// `None` when this client has no process to report or the supervisor has
    /// not produced it in time. The report includes the stderr the reader
    /// drained after the exit, which is the most specific detail a failure row
    /// can carry.
    pub(crate) async fn wait_for_exit(&self, timeout: Duration) -> Option<ExitReport> {
        let deadline = tokio::time::Instant::now() + timeout;
        loop {
            if let Some(report) = self.exit_report() {
                return Some(report);
            }
            let notified = self.shared.exit_notify.notified();
            if let Some(report) = self.exit_report() {
                return Some(report);
            }
            match tokio::time::timeout_at(deadline, notified).await {
                Ok(()) => {}
                Err(_) => return self.exit_report(),
            }
        }
    }

    /// Whether the transport has closed.
    pub fn is_closed(&self) -> bool {
        self.shared.health.is_closed()
    }

    /// The error for a request this transport can no longer carry.
    ///
    /// It names the close the client observed (a stdout EOF, a read error, a
    /// writer failure, or the process exit) instead of always blaming a write:
    /// the daemon's failure row is built from it.
    fn closed_error(&self, message: &str) -> AcpError {
        AcpError::Closed {
            message: message.to_string(),
            kind: self
                .shared
                .health
                .close_kind()
                .unwrap_or(TransportCloseKind::Write),
        }
    }

    /// A lock-free view of the transport's health, for readers that must never
    /// wait on the client's session lock (the daemon's event pump).
    pub fn transport_health(&self) -> TransportHealth {
        self.shared.health.clone()
    }

    /// Kills the process group immediately. Safe to call from `Drop`.
    pub fn kill(&self) {
        self.shared.shutting_down.store(true, Ordering::SeqCst);
        self.shared.health.close();
        if let Some(pid) = self.shared.pid {
            signal_group(pid, GroupSignal::Kill);
        }
    }

    /// Stops the agent: close stdin, ask it to exit, then kill the group.
    pub async fn shutdown(&self) -> Result<(), AcpError> {
        if self.shared.shutting_down.swap(true, Ordering::SeqCst) {
            return Ok(());
        }
        self.shared.health.close();
        // Closing the frame channel ends the writer task, which drops the
        // child's stdin and lets a cooperative agent exit between turns.
        *lock(&self.shared.stdin_tx) = None;
        if let Some(pid) = self.shared.pid {
            signal_group(pid, GroupSignal::Terminate);
        }

        let supervisor = lock(&self.shared.supervisor).take();
        if let Some(mut supervisor) = supervisor {
            match tokio::time::timeout(SHUTDOWN_GRACE, &mut supervisor).await {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    tracing::warn!(target: "rein_harness::acp", %error, "ACP supervisor task failed");
                }
                Err(_) => {
                    if let Some(pid) = self.shared.pid {
                        signal_group(pid, GroupSignal::Kill);
                    }
                    match tokio::time::timeout(KILL_GRACE, &mut supervisor).await {
                        Ok(Ok(())) => {}
                        Ok(Err(error)) => {
                            tracing::warn!(target: "rein_harness::acp", %error, "ACP supervisor task failed after kill");
                        }
                        Err(_) => supervisor.abort(),
                    }
                }
            }
        }
        if let Some(writer) = lock(&self.shared.writer).take() {
            writer.abort();
        }
        if let Some(reader) = lock(&self.shared.reader).take() {
            reader.abort();
        }
        fail_pending(
            &self.shared,
            AcpError::Closed {
                message: "the ACP client was shut down".into(),
                kind: TransportCloseKind::Write,
            },
        );
        Ok(())
    }

    async fn notify(&self, method: &str, params: Value) -> Result<(), AcpError> {
        if self.is_closed() {
            return Err(self.closed_error("the ACP client is shut down"));
        }
        self.send_frame(
            json!({
                "jsonrpc": JSONRPC_VERSION,
                "method": method,
                "params": params,
            }),
            method,
        )
        .await
    }

    async fn call(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<Value, AcpError> {
        self.call_sequenced(method, params, timeout)
            .await
            .map(|(_, result)| result)
    }

    /// [`Self::call`], also returning the reply frame's sequence number.
    async fn call_sequenced(
        &self,
        method: &str,
        params: Value,
        timeout: Option<Duration>,
    ) -> Result<(u64, Value), AcpError> {
        let started = self.begin_call(method, params, false).await?;
        started.wait(timeout).await
    }

    /// Registers a request and hands it to the writer.
    ///
    /// When `track_write` is set, this does not return until the writer has
    /// flushed the frame to the agent.
    async fn begin_call(
        &self,
        method: &str,
        params: Value,
        track_write: bool,
    ) -> Result<StartedCall, AcpError> {
        if self.is_closed() {
            return Err(self.closed_error("the ACP client is shut down"));
        }
        #[cfg(test)]
        let registration_pause = lock(&self.shared.registration_pause).clone();
        #[cfg(test)]
        if let Some(pause) = registration_pause {
            pause.reached.notify_one();
            pause.resume.notified().await;
        }
        let id = self.shared.next_id.fetch_add(1, Ordering::Relaxed);
        let key = id_key(&json!(id));
        let (sender, receiver) = oneshot::channel();
        {
            // The reader drains the pending map when stdout closes. Checking
            // the closed state under that same lock is what makes teardown
            // either drain this request or reject its registration: a request
            // inserted after the drain would wait for a reply no reader can
            // deliver.
            let mut pending = lock(&self.shared.pending);
            if self.is_closed() {
                return Err(self.closed_error("the ACP client is shut down"));
            }
            pending.insert(key.clone(), sender);
        }

        let frame = json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": id,
            "method": method,
            "params": params,
        });
        let deadline = tokio::time::Instant::now() + PROMPT_WRITE_TIMEOUT;
        let written = if track_write {
            let (written_tx, written_rx) = oneshot::channel();
            // Enqueueing and flushing share one deadline. A full writer queue
            // must not postpone the clock, or an agent that stopped reading
            // stdin could hold the daemon for as long as the queue drains.
            match tokio::time::timeout_at(
                deadline,
                self.send_frame_tracked(frame, written_tx, method),
            )
            .await
            {
                Ok(Ok(())) => {}
                Ok(Err(error)) => {
                    lock(&self.shared.pending).remove(&key);
                    return Err(error);
                }
                Err(_) => {
                    lock(&self.shared.pending).remove(&key);
                    // The frame never reached the writer; tear the transport
                    // down so a later send cannot slip it out.
                    teardown_transport(
                        &self.shared,
                        "the ACP agent stopped accepting frames".into(),
                    );
                    return Err(AcpError::Timeout {
                        method: method.to_string(),
                        seconds: PROMPT_WRITE_TIMEOUT.as_secs(),
                    });
                }
            }
            Some(written_rx)
        } else {
            if let Err(error) = self.send_frame(frame, method).await {
                lock(&self.shared.pending).remove(&key);
                return Err(error);
            }
            None
        };
        if let Some(written) = written {
            match tokio::time::timeout_at(deadline, written).await {
                Ok(Ok(Ok(()))) => {}
                Ok(Ok(Err(detail))) => {
                    lock(&self.shared.pending).remove(&key);
                    // The writer saw a real I/O failure on this frame. Keep
                    // what it said: the daemon's one failure row is built from
                    // this error, and "the writer exited" alone would lose the
                    // reason the agent's stdin is gone.
                    let message =
                        format!("the ACP writer failed before the request was written: {detail}");
                    teardown_transport(&self.shared, message.clone());
                    return Err(AcpError::Closed {
                        message,
                        kind: TransportCloseKind::Write,
                    });
                }
                Ok(Err(_)) => {
                    lock(&self.shared.pending).remove(&key);
                    // The writer that held this frame is gone without writing
                    // it, so no reply can ever come: the transport is dead even
                    // if the reader is still open. Tear it down before waking
                    // anyone, so a later send cannot find an open client.
                    teardown_transport(
                        &self.shared,
                        "the ACP writer exited before the request was written".into(),
                    );
                    return Err(AcpError::Closed {
                        message: "the ACP writer exited before the request was written".into(),
                        kind: TransportCloseKind::Write,
                    });
                }
                Err(_) => {
                    lock(&self.shared.pending).remove(&key);
                    // The agent stopped reading stdin mid-frame. Tear the
                    // transport down so the blocked frame can never be written
                    // later, and kill the process it was talking to.
                    teardown_transport(&self.shared, "the ACP agent stopped reading frames".into());
                    return Err(AcpError::Timeout {
                        method: method.to_string(),
                        seconds: PROMPT_WRITE_TIMEOUT.as_secs(),
                    });
                }
            }
        }

        Ok(StartedCall {
            method: method.to_string(),
            key,
            receiver,
            shared: self.shared.clone(),
        })
    }

    /// Enqueues one frame, bounded by the write deadline.
    ///
    /// Every frame goes through here, not only prompts: a full writer queue
    /// must never hold a Stop (a cancel), a mode change or a shutdown forever.
    /// On expiry the writer is aborted so the blocked frame cannot be written
    /// later, and the agent is killed like a timed-out prompt.
    async fn send_frame(&self, frame: Value, method: &str) -> Result<(), AcpError> {
        self.send_outgoing(
            OutgoingFrame {
                frame,
                written: None,
            },
            method,
        )
        .await
    }

    async fn send_frame_tracked(
        &self,
        frame: Value,
        written: oneshot::Sender<Result<(), String>>,
        method: &str,
    ) -> Result<(), AcpError> {
        self.send_outgoing(
            OutgoingFrame {
                frame,
                written: Some(written),
            },
            method,
        )
        .await
    }

    async fn send_outgoing(&self, outgoing: OutgoingFrame, method: &str) -> Result<(), AcpError> {
        let deadline = tokio::time::Instant::now() + PROMPT_WRITE_TIMEOUT;
        self.send_outgoing_by(outgoing, method, deadline, PROMPT_WRITE_TIMEOUT)
            .await
    }

    /// [`Self::send_outgoing`] against a deadline the caller shares with
    /// other frames; `budget` is what a timeout reports.
    async fn send_outgoing_by(
        &self,
        outgoing: OutgoingFrame,
        method: &str,
        deadline: tokio::time::Instant,
        budget: Duration,
    ) -> Result<(), AcpError> {
        let sender = lock(&self.shared.stdin_tx).clone();
        let Some(sender) = sender else {
            return Err(AcpError::Closed {
                message: "the ACP agent stdin is closed".into(),
                kind: TransportCloseKind::Write,
            });
        };
        match tokio::time::timeout_at(deadline, sender.send(outgoing)).await {
            Ok(Ok(())) => Ok(()),
            Ok(Err(_)) => Err(AcpError::Closed {
                message: "the ACP writer task has exited".into(),
                kind: TransportCloseKind::Write,
            }),
            Err(_) => {
                teardown_transport(&self.shared, "the ACP agent stopped reading frames".into());
                Err(AcpError::Timeout {
                    method: method.to_string(),
                    seconds: budget.as_secs(),
                })
            }
        }
    }
}

impl StartedCall {
    async fn wait(self, timeout: Option<Duration>) -> Reply {
        let outcome = match timeout {
            Some(timeout) => match tokio::time::timeout(timeout, self.receiver).await {
                Ok(outcome) => outcome,
                Err(_) => {
                    lock(&self.shared.pending).remove(&self.key);
                    return Err(AcpError::Timeout {
                        method: self.method,
                        seconds: timeout.as_secs(),
                    });
                }
            },
            None => self.receiver.await,
        };
        match outcome {
            Ok(result) => result,
            Err(_) => Err(AcpError::Cancelled {
                method: self.method,
            }),
        }
    }
}

impl Drop for AcpClient {
    fn drop(&mut self) {
        // The shared state may still be held by the reader/writer tasks, so a
        // Drop on the last clone is not guaranteed to run here. The adapter
        // also calls `kill` explicitly; this is a best-effort backstop.
    }
}

/// Publishes `event` in the order the reader read it.
///
/// Never blocks on the consumer: the bounded channel is fed by one forwarder
/// task, so a slow bridge can delay delivery but never stop the reader from
/// reading (and resolving) the agent's replies.
///
/// Every non-settlement event is counted against one bound: at most
/// `READER_QUEUE_MULTIPLE` session queues of session updates, unknown
/// notifications and unparseable-frame errors may be waiting for the
/// forwarder. One that arrives with no room is dropped and counted. Dropping
/// the newest keeps the read side independent of how fast the bridge drains; it
/// is the only loss this queue makes. A settlement (`PromptStarted`,
/// `Settled`) stays in the same order but is never counted or dropped: losing
/// one would leave a turn hanging.
///
/// Permission requests take the reserved queue, counted against
/// [`RESERVED_QUEUE_CAPACITY`] and never dropped because of an update backlog.
/// The terminal reports (`TransportClosed`, `Closed`, `Exited`) take their own
/// queue and are never counted or dropped: they are naturally a handful per
/// turn, and a permission backlog must not delay an exit. When the session
/// channel is blocked, or more than one session queue of counted events is
/// waiting, the forwarder gives a reserved event the next slot, so a flood of
/// text can never make a permission handshake or the exit report wait behind
/// all of it. While the consumer keeps up, the lanes are merged by the sequence
/// assigned here, so delivery keeps the reader's order.
fn publish(shared: &Arc<Shared>, event: AcpEvent) -> bool {
    let sequence = shared.next_sequence.fetch_add(1, Ordering::SeqCst);
    if is_counted_event(&event) {
        let queued = shared.queued_updates.fetch_add(1, Ordering::SeqCst) + 1;
        if queued > reader_queue_capacity(&shared.config) {
            shared.queued_updates.fetch_sub(1, Ordering::SeqCst);
            let dropped = shared.dropped_updates.fetch_add(1, Ordering::SeqCst) + 1;
            if dropped == 1 || dropped % 1_000 == 0 {
                tracing::warn!(
                    dropped,
                    "the ACP event consumer is not keeping up; dropping events"
                );
            }
            return false;
        }
        let published = shared.reader_events.send((sequence, event)).is_ok();
        if !published {
            shared.queued_updates.fetch_sub(1, Ordering::SeqCst);
        }
        if published {
            shared.reader_published.fetch_add(1, Ordering::SeqCst);
        }
        return published;
    }
    let queue = if is_terminal_report(&event) {
        &shared.reader_terminal
    } else if matches!(event, AcpEvent::PermissionRequest { .. }) {
        let queued = shared.queued_permissions.fetch_add(1, Ordering::SeqCst) + 1;
        if queued > RESERVED_QUEUE_CAPACITY {
            shared.queued_permissions.fetch_sub(1, Ordering::SeqCst);
            let dropped = shared.dropped_permissions.fetch_add(1, Ordering::SeqCst) + 1;
            if dropped == 1 || dropped % 1_000 == 0 {
                tracing::warn!(
                    dropped,
                    "the ACP agent is asking faster than permission requests are answered; dropping them"
                );
            }
            return false;
        }
        &shared.reader_control
    } else {
        &shared.reader_events
    };
    let permission = matches!(event, AcpEvent::PermissionRequest { .. });
    let published = queue.send((sequence, event)).is_ok();
    if published {
        shared.reader_published.fetch_add(1, Ordering::SeqCst);
    } else if permission {
        shared.queued_permissions.fetch_sub(1, Ordering::SeqCst);
    }
    published
}

/// Whether `event` is counted against the reader's one total bound.
///
/// Every event that is neither a settlement nor one of the reserved events is
/// counted, including unknown notifications and the error an unparseable stdout
/// line produces: those can flood just as a chatty agent's text can. An update
/// of the options, the mode or the slash commands is the exception: it changes
/// what the session offers, it is rare, and losing it would leave that stale,
/// so like a settlement it keeps its place and is never dropped.
fn is_counted_event(event: &AcpEvent) -> bool {
    match event {
        AcpEvent::SessionUpdate {
            update:
                AcpUpdate::ConfigOptions { .. }
                | AcpUpdate::CurrentMode { .. }
                | AcpUpdate::AvailableCommands { .. },
            ..
        } => false,
        AcpEvent::SessionUpdate { .. } | AcpEvent::Notification { .. } | AcpEvent::Error { .. } => {
            true
        }
        _ => false,
    }
}

/// Whether `event` reports that the transport is gone.
///
/// These take their own queue so a permission backlog can never delay them.
fn is_terminal_report(event: &AcpEvent) -> bool {
    matches!(
        event,
        AcpEvent::TransportClosed { .. } | AcpEvent::Closed { .. } | AcpEvent::Exited { .. }
    )
}

/// The most ordinary updates the reader queue may hold.
fn reader_queue_capacity(config: &AcpClientConfig) -> usize {
    config.event_capacity.max(16) * READER_QUEUE_MULTIPLE
}

fn spawn_writer<W>(
    mut stdin: W,
    mut frames: mpsc::Receiver<OutgoingFrame>,
    shared: Arc<Shared>,
) -> tokio::task::JoinHandle<()>
where
    W: AsyncWrite + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        while let Some(outgoing) = frames.recv().await {
            let OutgoingFrame { frame, written } = outgoing;
            if frame.is_null() {
                // A flush barrier: every frame queued before it is written.
                if let Some(written) = written {
                    let _ = written.send(Ok(()));
                }
                continue;
            }
            let mut bytes = match serde_json::to_vec(&frame) {
                Ok(bytes) => bytes,
                Err(error) => {
                    publish(
                        &shared,
                        AcpEvent::Error {
                            message: format!("failed to encode an ACP frame: {error}"),
                            retryable: false,
                        },
                    );
                    continue;
                }
            };
            bytes.push(b'\n');
            if let Err(error) = stdin.write_all(&bytes).await {
                let detail = error.to_string();
                // Mark the transport closed and stop the process group before
                // waking any caller: a prompt that observes this failure must
                // never find an open client or a live agent behind it.
                close_transport(&shared);
                // The agent may have written its last diagnostic just before
                // the pipe broke. The caller's failure row is built from this
                // error plus `stderr_tail()`, so let the reader drain the pipe
                // (the process was just killed, so it closes) before either is
                // published. Bounded: a grandchild may hold the pipe open, and
                // a client over a test's pipe pair has no reader to wait for.
                if shared.pid.is_some() {
                    let _ = shared.stderr.wait_closed(STDERR_DRAIN_GRACE).await;
                }
                fail_pending(
                    &shared,
                    AcpError::Closed {
                        message: format!("the ACP agent stdin stopped accepting frames: {detail}"),
                        kind: TransportCloseKind::Write,
                    },
                );
                publish(
                    &shared,
                    AcpEvent::TransportClosed {
                        message: format!("failed to write to the ACP agent: {detail}"),
                        retryable: false,
                        kind: TransportCloseKind::Write,
                    },
                );
                // The caller's one failure row is built from this: name the
                // writer's own I/O error, not just that the writer left.
                if let Some(written) = written {
                    let _ = written.send(Err(detail));
                }
                break;
            }
            if let Err(error) = stdin.flush().await {
                let detail = error.to_string();
                close_transport(&shared);
                // See the write failure above: the row this wakes carries both
                // the I/O error and whatever the agent last wrote.
                if shared.pid.is_some() {
                    let _ = shared.stderr.wait_closed(STDERR_DRAIN_GRACE).await;
                }
                fail_pending(
                    &shared,
                    AcpError::Closed {
                        message: format!("the ACP agent stdin stopped accepting frames: {detail}"),
                        kind: TransportCloseKind::Write,
                    },
                );
                publish(
                    &shared,
                    AcpEvent::TransportClosed {
                        message: format!("failed to flush the ACP agent stdin: {detail}"),
                        retryable: false,
                        kind: TransportCloseKind::Write,
                    },
                );
                if let Some(written) = written {
                    let _ = written.send(Err(detail));
                }
                break;
            }
            if let Some(written) = written {
                let _ = written.send(Ok(()));
            }
        }
        // Dropping `stdin` sends EOF.
    })
}

fn spawn_reader<R>(
    mut lines: crate::worker_lines::Lines<R>,
    shared: Arc<Shared>,
) -> tokio::task::JoinHandle<()>
where
    R: AsyncRead + Unpin + Send + 'static,
{
    tokio::spawn(async move {
        // The close this reader observed: a failed read is not the same as the
        // stdout ending, and the pending calls it wakes must say which.
        let mut close_kind = TransportCloseKind::Eof;
        let mut bad_frames = BadFrames::default();
        loop {
            let line = match lines.next_line().await {
                Ok(Some(line)) => line,
                Ok(None) => break,
                Err(error) => {
                    close_kind = TransportCloseKind::Read;
                    publish(
                        &shared,
                        AcpEvent::TransportClosed {
                            message: format!("failed to read the ACP agent stdout: {error}"),
                            retryable: false,
                            kind: TransportCloseKind::Read,
                        },
                    );
                    break;
                }
            };
            let line = line.trim();
            if line.is_empty() {
                continue;
            }
            // A stray log line or a frame rein cannot decode has no request to
            // fail: it is logged and skipped, never a failure on the turn. Only
            // a long run of them means the agent's output is broken.
            let frame: Value = match serde_json::from_str(line) {
                Ok(frame) => frame,
                Err(_) => {
                    if let Some(event) = bad_frames.bad(BadFrame::NotJson, line.len()) {
                        publish(&shared, event);
                    }
                    continue;
                }
            };
            if frame.get("method").is_none() && frame.get("id").is_none() {
                if let Some(event) = bad_frames.bad(BadFrame::NoMethodOrId, line.len()) {
                    publish(&shared, event);
                }
                continue;
            }
            bad_frames.good();

            // One order for replies and notifications alike: the order the
            // agent wrote them.
            let seq = shared.frame_seq.fetch_add(1, Ordering::SeqCst) + 1;
            if let Some(method) = frame.get("method").and_then(Value::as_str) {
                let method = method.to_string();
                let params = frame.get("params").cloned().unwrap_or(Value::Null);
                match frame.get("id").cloned() {
                    Some(id) => handle_inbound(&shared, id, &method, params).await,
                    None => handle_notification(&shared, seq, &method, params).await,
                }
            } else if let Some(id) = frame.get("id") {
                resolve_response(&shared, seq, id.clone(), &frame);
            }
        }

        // The agent's stdout is gone: no reply can ever come back. Mark the
        // transport dead before failing the pending calls, so a prompt that
        // fails because of this can see why. This runs only after every line
        // already in the pipe was read, so a reply the agent wrote before
        // exiting is resolved rather than failed; the supervisor waits for
        // this reader to reach EOF for exactly that reason.
        shared.health.close_with(close_kind);
        fail_pending(
            &shared,
            AcpError::Closed {
                message: "the ACP agent stdout closed".into(),
                kind: close_kind,
            },
        );
        if !shared.shutting_down.load(Ordering::SeqCst) {
            publish(
                &shared,
                AcpEvent::Closed {
                    message: "the ACP agent stdout closed".into(),
                    kind: close_kind,
                },
            );
        }
    })
}

/// How many lines in a row that are not ACP frames mean the agent's output is
/// broken rather than chatty.
const BAD_FRAME_STREAK: usize = 64;

/// A shape of agent output the reader skips.
#[derive(Clone, Copy, Debug)]
enum BadFrame {
    /// The line is not JSON.
    NotJson,
    /// JSON with neither a method nor an id.
    NoMethodOrId,
}

impl BadFrame {
    fn bit(self) -> u8 {
        match self {
            Self::NotJson => 1,
            Self::NoMethodOrId => 2,
        }
    }

    fn label(self) -> &'static str {
        match self {
            Self::NotJson => "not JSON",
            Self::NoMethodOrId => "neither method nor id",
        }
    }
}

/// The reader's account of skipped lines: one warning per shape, then debug,
/// and one failure row per unbroken run of [`BAD_FRAME_STREAK`] lines.
///
/// The line itself is never logged: it can hold anything the agent printed.
#[derive(Debug, Default)]
struct BadFrames {
    streak: usize,
    warned: u8,
    reported: bool,
}

impl BadFrames {
    /// A real frame ends the run.
    fn good(&mut self) {
        self.streak = 0;
        self.reported = false;
    }

    /// Records a skipped line; returns the failure to publish when it makes
    /// the run long enough to mean the output is broken.
    fn bad(&mut self, shape: BadFrame, bytes: usize) -> Option<AcpEvent> {
        self.streak += 1;
        if self.warned & shape.bit() == 0 {
            self.warned |= shape.bit();
            tracing::warn!(
                target: "rein_harness::acp",
                shape = shape.label(),
                bytes,
                "skipped a line from the ACP agent that is not a protocol frame; \
                 later lines of this shape are logged at debug"
            );
        } else {
            tracing::debug!(
                target: "rein_harness::acp",
                shape = shape.label(),
                bytes,
                streak = self.streak,
                "skipped a line from the ACP agent that is not a protocol frame"
            );
        }
        if self.streak < BAD_FRAME_STREAK || self.reported {
            return None;
        }
        self.reported = true;
        Some(AcpEvent::Error {
            message: format!(
                "unparseable ACP output: the agent wrote {BAD_FRAME_STREAK} lines in a row \
                 that are not protocol frames"
            ),
            retryable: false,
        })
    }
}

async fn handle_notification(shared: &Arc<Shared>, seq: u64, method: &str, params: Value) {
    if method == "session/update" {
        if let Some((session_id, update)) = parse_session_update(&params) {
            for (owner, progress) in lock(&shared.replays).values() {
                if *owner == session_id {
                    progress.notify_one();
                }
            }
            record_announcement(shared, seq, &session_id, &update);
            // Tag the update with the prompt it follows. The reader reads the
            // generation when it reads the frame, so an update read while no
            // prompt runs is tagged 0 and dropped by the bridge.
            let generation = shared.prompt_generation.load(Ordering::SeqCst);
            if shared.config.vendor == super::AcpVendor::Fx
                && let AcpUpdate::ToolCall { tool_call } | AcpUpdate::ToolCallUpdate { tool_call } =
                    &update
                && super::fx::launches_subagent(tool_call)
            {
                shared.fx_subagents.store(true, Ordering::SeqCst);
            }
            let meta = params.pointer("/update/_meta").cloned();
            publish(
                shared,
                AcpEvent::SessionUpdate {
                    generation,
                    session_id,
                    update,
                    meta: meta.unwrap_or_default(),
                },
            );
            return;
        }
    }
    publish(
        shared,
        AcpEvent::Notification {
            method: method.to_string(),
            params,
        },
    );
}

/// Keeps what describes the session rather than a turn.
fn record_announcement(shared: &Shared, seq: u64, session_id: &str, update: &AcpUpdate) {
    if !matches!(
        update,
        AcpUpdate::CurrentMode { .. }
            | AcpUpdate::ConfigOptions { .. }
            | AcpUpdate::AvailableCommands { .. }
    ) {
        return;
    }
    let mut announced = lock(&shared.announced);
    if announced.len() >= ANNOUNCED_SESSIONS && !announced.contains_key(session_id) {
        return;
    }
    let session = announced.entry(session_id.to_owned()).or_default();
    match update {
        AcpUpdate::CurrentMode { mode_id } if !mode_id.is_empty() => {
            session.mode = Some((seq, mode_id.clone()));
        }
        AcpUpdate::ConfigOptions { config } if config.is_array() => {
            session.config = Some(AcpConfigSnapshot {
                seq,
                config: config.clone(),
            });
        }
        AcpUpdate::AvailableCommands { commands } => session.commands = Some(commands.clone()),
        _ => {}
    }
}

async fn handle_inbound(shared: &Arc<Shared>, id: Value, method: &str, params: Value) {
    match method {
        "fs/read_text_file" => {
            let result = read_text_file(shared, &params);
            match result {
                Ok(content) => {
                    send_response(shared, id, json!({"content": content})).await;
                }
                Err(error) => {
                    send_rpc_error(shared, id, -32_000, &error.to_string()).await;
                }
            }
        }
        "fs/write_text_file" => {
            let result = write_text_file(shared, &params);
            match result {
                Ok(()) => send_response(shared, id, json!({})).await,
                Err(error) => {
                    send_rpc_error(shared, id, -32_000, &error.to_string()).await;
                }
            }
        }
        "session/request_permission" => {
            let request = AcpPermissionRequest::from_value(&params);
            let generation = shared.prompt_generation.load(Ordering::SeqCst);
            let published = publish(
                shared,
                AcpEvent::PermissionRequest {
                    request_id: id.clone(),
                    request,
                    generation,
                },
            );
            if !published {
                // A permission request the reserved queue could not take has no
                // consumer, and ACP has no "the client dropped it" outcome: an
                // unanswered request would leave the agent waiting (and the
                // turn hanging) forever. Answer it here with the protocol's
                // cancellation outcome, the same reply Stop sends.
                send_response(shared, id, json!({"outcome": {"outcome": "cancelled"}})).await;
            }
        }
        "terminal/create"
        | "terminal/output"
        | "terminal/wait_for_exit"
        | "terminal/kill"
        | "terminal/release" => {
            send_rpc_error(
                shared,
                id,
                -32_601,
                "this client did not advertise terminal support",
            )
            .await;
        }
        other => {
            send_rpc_error(shared, id, -32_601, &format!("method not found: {other}")).await;
        }
    }
}

async fn send_response(shared: &Arc<Shared>, id: Value, result: Value) {
    let _ = send_from_reader(
        shared,
        json!({"jsonrpc": JSONRPC_VERSION, "id": id, "result": result}),
    )
    .await;
}

async fn send_rpc_error(shared: &Arc<Shared>, id: Value, code: i64, message: &str) {
    let _ = send_from_reader(
        shared,
        json!({
            "jsonrpc": JSONRPC_VERSION,
            "id": id,
            "error": {"code": code, "message": message},
        }),
    )
    .await;
}

/// Enqueues a frame the reader produced (`fs/*` replies, permission answers).
///
/// The reply goes through the same bounded frame queue as every other frame:
/// a full writer queue must not park the reader forever, because the reader is
/// also what notices the agent's stdout closing. On expiry the transport is
/// torn down like a timed-out prompt, so a half-written reply is never sent.
async fn send_from_reader(shared: &Arc<Shared>, frame: Value) -> Result<(), AcpError> {
    let sender = lock(&shared.stdin_tx).clone();
    let Some(sender) = sender else {
        return Err(AcpError::Closed {
            message: "the ACP agent stdin is closed".into(),
            kind: TransportCloseKind::Write,
        });
    };
    match tokio::time::timeout(
        PROMPT_WRITE_TIMEOUT,
        sender.send(OutgoingFrame {
            frame,
            written: None,
        }),
    )
    .await
    {
        Ok(Ok(())) => Ok(()),
        Ok(Err(_)) => Err(AcpError::Closed {
            message: "the ACP writer task has exited".into(),
            kind: TransportCloseKind::Write,
        }),
        Err(_) => {
            teardown_transport(
                shared,
                "the ACP agent stopped accepting frames from the client".into(),
            );
            Err(AcpError::Timeout {
                method: "client reply".into(),
                seconds: PROMPT_WRITE_TIMEOUT.as_secs(),
            })
        }
    }
}

/// Marks a dead transport closed and kills the agent's process group.
///
/// Splitting this from [`fail_pending`] lets a caller publish the closed state
/// and the process cleanup before any waiting call can observe its error. The
/// writer task calls it on itself, so it never aborts the writer here.
fn close_transport(shared: &Arc<Shared>) {
    shared.shutting_down.store(true, Ordering::SeqCst);
    shared.health.close();
    *lock(&shared.stdin_tx) = None;
    if let Some(pid) = shared.pid {
        signal_group(pid, GroupSignal::Kill);
    }
}

/// Tears a stuck transport down: no later frame may reach the agent, and the
/// process is killed so nothing keeps talking to a pipe nobody drains.
fn teardown_transport(shared: &Arc<Shared>, message: String) {
    close_transport(shared);
    if let Some(writer) = lock(&shared.writer).take() {
        writer.abort();
    }
    fail_pending(
        shared,
        AcpError::Closed {
            message: message.clone(),
            kind: TransportCloseKind::Write,
        },
    );
    if !publish(
        shared,
        AcpEvent::TransportClosed {
            message,
            retryable: false,
            kind: TransportCloseKind::Write,
        },
    ) {
        // The queue only fails once its forwarder and receiver are gone, which
        // is a client nobody is reading any more; the closed transport is
        // visible through `is_closed` either way.
        tracing::debug!(
            target: "rein_harness::acp",
            "could not report the torn-down transport"
        );
    }
}

/// `params` with `extra`'s fields added; a field `params` already has wins.
fn with_extra(mut params: Value, extra: &Map<String, Value>) -> Value {
    if let Some(fields) = params.as_object_mut() {
        for (key, value) in extra {
            fields.entry(key.clone()).or_insert_with(|| value.clone());
        }
    }
    params
}

/// The sequence an opening reply's option list is stamped with.
///
/// Only a reply that carries a `configOptions` array (an explicit `[]`
/// included) describes the options; one without it says nothing, so an
/// announcement the agent sent before it must still be applied.
fn opening_config_seq(result: &Value, seq: u64) -> u64 {
    if field(result, &["configOptions", "config_options"]).is_some_and(Value::is_array) {
        seq
    } else {
        0
    }
}

fn resolve_response(shared: &Arc<Shared>, seq: u64, id: Value, frame: &Value) {
    let key = id_key(&id);
    let Some(sender) = lock(&shared.pending).remove(&key) else {
        return;
    };
    let outcome = if let Some(error) = frame.get("error") {
        let message = error
            .get("message")
            .and_then(Value::as_str)
            .unwrap_or("unknown ACP error");
        let data = error.get("data");
        Err(AcpError::Rpc {
            code: error.get("code").and_then(Value::as_i64).unwrap_or(-32_603),
            message: shared.config.hide_credentials(message),
            reason: super::rpc_error::reason(message, data, |text| {
                shared.config.hide_credentials(text)
            }),
            data: data.cloned(),
        })
    } else {
        Ok((seq, frame.get("result").cloned().unwrap_or(Value::Null)))
    };
    let _ = sender.send(outcome);
}

fn fail_pending(shared: &Arc<Shared>, error: AcpError) {
    let pending: Vec<_> = lock(&shared.pending).drain().map(|(_, tx)| tx).collect();
    for sender in pending {
        let _ = sender.send(Err(clone_error(&error)));
    }
}

fn clone_error(error: &AcpError) -> AcpError {
    match error {
        AcpError::Spawn { program, message } => AcpError::Spawn {
            program: program.clone(),
            message: message.clone(),
        },
        AcpError::Closed { message, kind } => AcpError::Closed {
            message: message.clone(),
            kind: *kind,
        },
        AcpError::Protocol { message } => AcpError::Protocol {
            message: message.clone(),
        },
        AcpError::Rpc {
            code,
            message,
            reason,
            data,
        } => AcpError::Rpc {
            code: *code,
            message: message.clone(),
            reason: reason.clone(),
            data: data.clone(),
        },
        AcpError::Timeout { method, seconds } => AcpError::Timeout {
            method: method.clone(),
            seconds: *seconds,
        },
        AcpError::Cancelled { method } => AcpError::Cancelled {
            method: method.clone(),
        },
        AcpError::OutsideWorkspace { path } => AcpError::OutsideWorkspace { path: path.clone() },
        AcpError::Unsupported { feature } => AcpError::Unsupported {
            feature: feature.clone(),
        },
    }
}

/// A JSON-RPC id as a map key.
pub(crate) fn id_key(id: &Value) -> String {
    match id {
        Value::String(text) => format!("s:{text}"),
        other => format!("n:{other}"),
    }
}

fn read_text_file(shared: &Arc<Shared>, params: &Value) -> Result<String, AcpError> {
    if !shared.config.fs_read {
        return Err(AcpError::Unsupported {
            feature: "fs/read_text_file".into(),
        });
    }
    let requested =
        params
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| AcpError::Protocol {
                message: "fs/read_text_file requires a path".into(),
            })?;
    let path = allowed_path(
        &shared.workspace,
        &shared.config.extra_dirs,
        requested,
        false,
    )?;
    let metadata = std::fs::metadata(&path).map_err(|error| AcpError::Protocol {
        message: format!("failed to stat {}: {error}", path.display()),
    })?;
    if metadata.len() > MAX_READ_BYTES {
        return Err(AcpError::Protocol {
            message: format!(
                "{} is {} bytes, above the {} byte read cap",
                path.display(),
                metadata.len(),
                MAX_READ_BYTES
            ),
        });
    }
    let text = std::fs::read_to_string(&path).map_err(|error| AcpError::Protocol {
        message: format!("failed to read {}: {error}", path.display()),
    })?;

    let line = params.get("line").and_then(Value::as_u64).unwrap_or(0);
    let limit = params.get("limit").and_then(Value::as_u64).unwrap_or(0);
    if line == 0 && limit == 0 {
        return Ok(text);
    }
    let start = line.saturating_sub(1) as usize;
    let selected = text
        .lines()
        .skip(start)
        .take(if limit == 0 {
            usize::MAX
        } else {
            limit as usize
        })
        .collect::<Vec<_>>()
        .join("\n");
    Ok(selected)
}

fn write_text_file(shared: &Arc<Shared>, params: &Value) -> Result<(), AcpError> {
    if !shared.config.fs_write {
        return Err(AcpError::Unsupported {
            feature: "fs/write_text_file".into(),
        });
    }
    let requested =
        params
            .get("path")
            .and_then(Value::as_str)
            .ok_or_else(|| AcpError::Protocol {
                message: "fs/write_text_file requires a path".into(),
            })?;
    let content = params
        .get("content")
        .and_then(Value::as_str)
        .ok_or_else(|| AcpError::Protocol {
            message: "fs/write_text_file requires content".into(),
        })?;
    let path = allowed_path(
        &shared.workspace,
        &shared.config.extra_dirs,
        requested,
        true,
    )?;
    if let Some(parent) = path.parent()
        && !parent.exists()
    {
        std::fs::create_dir_all(parent).map_err(|error| AcpError::Protocol {
            message: format!("failed to create {}: {error}", parent.display()),
        })?;
    }
    std::fs::write(&path, content).map_err(|error| AcpError::Protocol {
        message: format!("failed to write {}: {error}", path.display()),
    })
}

/// Confines an agent-requested path to the session workspace or to one of the
/// project's other folders the thread was given.
fn allowed_path(
    workspace: &Path,
    extra_dirs: &[crate::extra_dirs::ExtraDir],
    requested: &str,
    write: bool,
) -> Result<PathBuf, AcpError> {
    let refused = match scoped_path(workspace, requested) {
        Err(refused @ AcpError::OutsideWorkspace { .. }) => refused,
        answer => return answer,
    };
    // A relative path always means the workspace.
    if Path::new(requested).is_absolute() {
        for dir in extra_dirs {
            if !(write && dir.read_only)
                && let Ok(path) = scoped_path(&dir.path, requested)
            {
                return Ok(path);
            }
        }
    }
    Err(refused)
}

/// Confines an agent-requested path to the session workspace.
fn scoped_path(workspace: &Path, requested: &str) -> Result<PathBuf, AcpError> {
    let requested_path = Path::new(requested);
    let candidate = if requested_path.is_absolute() {
        requested_path.to_path_buf()
    } else {
        workspace.join(requested_path)
    };
    let normalized = normalize_path(&candidate);
    if !normalized.starts_with(workspace) {
        return Err(AcpError::OutsideWorkspace {
            path: requested.to_string(),
        });
    }

    // Links are resolved from the deepest part of the path that exists, so
    // neither a linked folder above a missing one nor a dangling link leads a
    // write out of the workspace. A cloned repository can carry both.
    let failed = |error: std::io::Error| AcpError::Protocol {
        message: format!("failed to resolve {}: {error}", normalized.display()),
    };
    let mut existing = normalized.as_path();
    let mut missing = Vec::new();
    while let Err(error) = std::fs::symlink_metadata(existing) {
        if error.kind() != std::io::ErrorKind::NotFound {
            return Err(failed(error));
        }
        let (Some(parent), Some(name)) = (existing.parent(), existing.file_name()) else {
            return Err(failed(error));
        };
        missing.push(name);
        existing = parent;
    }
    let mut resolved = match std::fs::canonicalize(existing) {
        Ok(resolved) => resolved,
        // The entry is there but what it links to is not: writing it would
        // create the target, wherever that is.
        Err(error) if error.kind() == std::io::ErrorKind::NotFound => {
            return Err(AcpError::OutsideWorkspace {
                path: requested.to_string(),
            });
        }
        Err(error) => return Err(failed(error)),
    };
    if !resolved.starts_with(workspace) {
        return Err(AcpError::OutsideWorkspace {
            path: requested.to_string(),
        });
    }
    resolved.extend(missing.into_iter().rev());
    Ok(resolved)
}

fn normalize_path(path: &Path) -> PathBuf {
    let mut output = PathBuf::new();
    for component in path.components() {
        match component {
            Component::CurDir => {}
            Component::ParentDir => {
                output.pop();
            }
            Component::RootDir | Component::Prefix(_) => output.push(component.as_os_str()),
            Component::Normal(part) => output.push(part),
        }
    }
    output
}

fn lock<T>(mutex: &Mutex<T>) -> MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tokio::io::DuplexStream;

    #[tokio::test(flavor = "current_thread")]
    async fn an_option_update_behind_a_full_queue_is_never_dropped() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let mut config = AcpClientConfig::new("/usr/local/bin/fake-acp", workspace.path());
        config.event_capacity = 16;
        let cap = reader_queue_capacity(&config);
        let (client_write, _agent_read) = tokio::io::duplex(64 * 1024);
        let (mut agent_write, client_read) = tokio::io::duplex(64 * 1024);
        let client = AcpClient::start_for_test(config, client_read, client_write);
        // Nobody reads the events while the agent floods them.
        let mut events = client.take_events().expect("events");
        let flood = cap + 64;
        let mut frames = String::new();
        for index in 0..flood {
            frames.push_str(
                &json!({
                    "jsonrpc": "2.0",
                    "method": "session/update",
                    "params": {"sessionId": "s-1", "update": {
                        "sessionUpdate": "agent_message_chunk",
                        "content": {"type": "text", "text": format!("chunk {index}")}
                    }}
                })
                .to_string(),
            );
            frames.push('\n');
        }
        frames.push_str(
            &json!({
                "jsonrpc": "2.0",
                "method": "session/update",
                "params": {"sessionId": "s-1", "update": {
                    "sessionUpdate": "config_option_update",
                    "configOptions": [{"id": "thought", "type": "select", "options": []}]
                }}
            })
            .to_string(),
        );
        frames.push('\n');
        agent_write
            .write_all(frames.as_bytes())
            .await
            .expect("write the flood");
        agent_write.flush().await.expect("flush");
        for _ in 0..1_000 {
            if client.shared.frame_seq.load(Ordering::SeqCst) as usize > flood {
                break;
            }
            tokio::time::sleep(Duration::from_millis(1)).await;
        }
        assert!(
            client.shared.dropped_updates.load(Ordering::SeqCst) > 0,
            "the queue never overflowed, so this proves nothing"
        );

        let delivered = tokio::time::timeout(Duration::from_secs(5), async {
            while let Some(event) = events.recv().await {
                if let AcpEvent::SessionUpdate {
                    update: AcpUpdate::ConfigOptions { .. },
                    ..
                } = event
                {
                    return true;
                }
            }
            false
        })
        .await
        .expect("the option update never arrived");
        assert!(delivered, "the option update was dropped");
    }

    struct FakeAgent {
        reader: BufReader<DuplexStream>,
        writer: DuplexStream,
    }

    impl FakeAgent {
        async fn next(&mut self) -> Value {
            let mut line = String::new();
            self.reader
                .read_line(&mut line)
                .await
                .expect("read a frame");
            serde_json::from_str(line.trim()).expect("valid json from the client")
        }

        async fn send(&mut self, frame: Value) {
            let mut bytes = serde_json::to_vec(&frame).expect("encode");
            bytes.push(b'\n');
            self.writer.write_all(&bytes).await.expect("write");
            self.writer.flush().await.expect("flush");
        }

        async fn reply(&mut self, id: Value, result: Value) {
            self.send(json!({"jsonrpc": "2.0", "id": id, "result": result}))
                .await;
        }

        async fn error(&mut self, id: Value, code: i64, message: &str) {
            self.send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "error": {"code": code, "message": message}
            }))
            .await;
        }

        async fn notify(&mut self, method: &str, params: Value) {
            self.send(json!({"jsonrpc": "2.0", "method": method, "params": params}))
                .await;
        }

        async fn request(&mut self, id: Value, method: &str, params: Value) {
            self.send(json!({
                "jsonrpc": "2.0",
                "id": id,
                "method": method,
                "params": params
            }))
            .await;
        }
    }

    fn fake_pair(config: AcpClientConfig) -> (AcpClient, FakeAgent) {
        let (client_write, agent_read) = tokio::io::duplex(64 * 1024);
        let (agent_write, client_read) = tokio::io::duplex(64 * 1024);
        let client = AcpClient::start(
            config,
            std::env::temp_dir(),
            client_read,
            client_write,
            None,
            StderrRing::new(),
        );
        (
            client,
            FakeAgent {
                reader: BufReader::new(agent_read),
                writer: agent_write,
            },
        )
    }

    fn config(workspace: &Path) -> AcpClientConfig {
        AcpClientConfig::new(PathBuf::from("/usr/local/bin/fake-acp"), workspace)
    }

    #[tokio::test]
    async fn initialize_reads_the_negotiated_version_and_capabilities() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut agent) = fake_pair(config(workspace.path()));
        let agent_task = tokio::spawn(async move {
            let request = agent.next().await;
            assert_eq!(request["method"], "initialize");
            assert_eq!(request["params"]["protocolVersion"], ACP_PROTOCOL_VERSION);
            assert_eq!(
                request["params"]["clientCapabilities"]["fs"]["readTextFile"],
                true
            );
            agent
                .reply(
                    request["id"].clone(),
                    json!({
                        "protocolVersion": 1,
                        "agentInfo": {"name": "Fake ACP", "version": "9.9.9"},
                        "agentCapabilities": {
                            "loadSession": true,
                            "promptCapabilities": {"image": true, "embeddedContext": true},
                            "sessionCapabilities": {"load": {}},
                        },
                        "authMethods": [{"id": "oauth", "name": "Log in"}],
                    }),
                )
                .await;
        });

        let info = client.initialize().await.expect("initialize");
        agent_task.await.expect("agent");
        assert_eq!(info.protocol_version, 1);
        assert_eq!(info.agent_name, "Fake ACP");
        assert!(info.capabilities.load_session);
        assert!(info.capabilities.image);
        assert!(info.capabilities.embedded_context);
        assert_eq!(info.auth_methods[0].id, "oauth");
        assert_eq!(
            client.server_info().expect("server info").agent_version,
            "9.9.9"
        );

        client.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn session_prompt_streams_updates_and_reports_usage() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut agent) = fake_pair(config(workspace.path()));
        let events = client.take_events().expect("events");

        let agent_task = tokio::spawn(async move {
            let request = agent.next().await;
            assert_eq!(request["method"], "initialize");
            agent
                .reply(
                    request["id"].clone(),
                    json!({"protocolVersion": 1, "agentInfo": {"name": "Fake"}}),
                )
                .await;

            let request = agent.next().await;
            assert_eq!(request["method"], "session/new");
            assert_eq!(request["params"]["mcpServers"][0]["type"], "http");
            agent
                .reply(
                    request["id"].clone(),
                    json!({
                        "sessionId": "s-1",
                        "models": {
                            "availableModels": [{"modelId": "gemini-4-argon-medium", "name": "Argon"}],
                            "currentModelId": "gemini-4-argon-medium"
                        },
                        "modes": {
                            "currentModeId": "default",
                            "availableModes": [{"id": "default", "name": "Default"}]
                        }
                    }),
                )
                .await;

            let request = agent.next().await;
            assert_eq!(request["method"], "session/prompt");
            assert_eq!(request["params"]["prompt"][0]["type"], "text");
            agent
                .notify(
                    "session/update",
                    json!({
                        "sessionId": "s-1",
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "pong"}
                        }
                    }),
                )
                .await;
            agent
                .reply(
                    request["id"].clone(),
                    json!({
                        "stopReason": "end_turn",
                        "usage": {"inputTokens": 10, "outputTokens": 2, "cachedReadTokens": 3}
                    }),
                )
                .await;
        });

        client.initialize().await.expect("initialize");
        let mcp = vec![super::super::protocol::AcpMcpServer::hub_http(
            "http://127.0.0.1:1/mcp",
            Some("secret"),
        )];
        let info = client
            .new_session(workspace.path(), &mcp)
            .await
            .expect("session");
        assert_eq!(info.session_id, "s-1");
        assert_eq!(
            info.resolve_model("gemini-4-argon").as_deref(),
            Some("gemini-4-argon-medium"),
            "a family prefix resolves to the currently selected concrete model"
        );
        assert_eq!(
            info.resolve_model("gemini-4-argon-medium").as_deref(),
            Some("gemini-4-argon-medium")
        );

        let result = client
            .prompt("s-1", &[PromptContent::text("ping")])
            .await
            .expect("prompt");
        assert_eq!(result.stop_reason, "end_turn");
        assert_eq!(result.usage.input_tokens, 10);

        agent_task.await.expect("agent");
        let mut events = events;
        let first = events.recv().await.expect("event");
        match first {
            AcpEvent::SessionUpdate {
                session_id, update, ..
            } => {
                assert_eq!(session_id, "s-1");
                assert_eq!(update.text().as_deref(), Some("pong"));
            }
            other => panic!("unexpected event {other:?}"),
        }

        client.shutdown().await.expect("shutdown");
    }

    #[tokio::test(start_paused = true)]
    async fn only_the_loading_sessions_updates_extend_a_replay() {
        for owner in ["loading", "noise"] {
            let dir = tempfile::tempdir().unwrap();
            let (client, mut agent) = fake_pair(config(dir.path()));
            let respond = async {
                let request = agent.next().await;
                for _ in 0..3 {
                    tokio::time::sleep(Duration::from_secs(60)).await;
                    let update = json!({
                        "sessionId": owner,
                        "update": {
                            "sessionUpdate": "agent_message_chunk",
                            "content": {"type": "text", "text": "progress"}
                        }
                    });
                    agent.notify("session/update", update).await;
                }
                agent.reply(request["id"].clone(), json!({})).await;
            };
            let (result, ()) =
                tokio::join!(client.load_session("loading", dir.path(), &[]), respond);
            if owner == "loading" {
                result.unwrap();
            } else {
                assert!(matches!(result, Err(AcpError::Timeout { .. })));
            }
            assert!(lock(&client.shared.pending).is_empty());
            assert!(client.take_events().is_some());
        }
    }

    #[tokio::test(start_paused = true)]
    async fn cancelling_a_replay_returns_the_event_receiver() {
        let dir = tempfile::tempdir().unwrap();
        let (client, mut agent) = fake_pair(config(dir.path()));
        tokio::select! {
            _ = client.load_session("loading", dir.path(), &[]) => panic!("no reply"),
            _ = agent.next() => {}
        }
        assert!(lock(&client.shared.pending).is_empty());
        assert!(client.take_events().is_some());
    }

    #[tokio::test(start_paused = true)]
    async fn a_prompt_the_agent_never_reads_times_out_and_kills_the_transport() {
        let workspace = tempfile::tempdir().expect("tempdir");
        // A tiny stdin buffer that nobody drains: the first frame fills it and
        // the writer blocks mid-write.
        let (client_write, _agent_read) = tokio::io::duplex(64);
        let (agent_write, client_read) = tokio::io::duplex(64);
        let client = AcpClient::start(
            config(workspace.path()),
            std::env::temp_dir(),
            client_read,
            client_write,
            None,
            StderrRing::new(),
        );
        let _agent_write = agent_write;

        let prompt = PromptContent::text("x".repeat(1024 * 1024));
        match client.start_prompt("s-1", &[prompt]).await {
            Err(AcpError::Timeout { method, seconds }) => {
                assert_eq!(method, "session/prompt");
                assert_eq!(seconds, PROMPT_WRITE_TIMEOUT.as_secs());
            }
            Err(other) => panic!("expected a prompt write timeout, got {other}"),
            Ok(_) => panic!("a stalled prompt write must not be reported as flushed"),
        }
        assert!(
            client.is_closed(),
            "the wedged transport is torn down so the half-written frame is never delivered"
        );
    }

    #[tokio::test(start_paused = true)]
    async fn a_full_writer_queue_times_out_and_aborts_the_blocked_writer() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client_write, _agent_read) = tokio::io::duplex(64);
        let (agent_write, client_read) = tokio::io::duplex(64);
        let client = Arc::new(AcpClient::start(
            config(workspace.path()),
            std::env::temp_dir(),
            client_read,
            client_write,
            None,
            StderrRing::new(),
        ));
        let _agent_write = agent_write;

        // The writer blocks on the first frame (nobody drains the pipe) and
        // the next 256 frames fill its queue, so the following enqueue has to
        // wait. Before the fix its timer had not started yet.
        let filler = client.clone();
        let filling = tokio::spawn(async move {
            for _ in 0..(FRAME_CHANNEL_CAPACITY + 2) {
                let _ = filler.cancel("s-1").await;
            }
        });
        for _ in 0..1_000 {
            let full = lock(&client.shared.stdin_tx)
                .as_ref()
                .is_some_and(|sender| sender.capacity() == 0);
            if full {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            lock(&client.shared.stdin_tx)
                .as_ref()
                .map(mpsc::Sender::capacity),
            Some(0),
            "the writer queue is full"
        );

        let prompt_client = client.clone();
        let prompt = tokio::spawn(async move {
            prompt_client
                .start_prompt("s-1", &[PromptContent::text("x".repeat(1024))])
                .await
                .map(|_| ())
        });
        let outcome = tokio::time::timeout(Duration::from_secs(30), prompt)
            .await
            .expect("the enqueue must share the write deadline")
            .expect("prompt task");
        match outcome {
            Err(AcpError::Timeout { method, seconds }) => {
                assert_eq!(method, "session/prompt");
                assert_eq!(seconds, PROMPT_WRITE_TIMEOUT.as_secs());
            }
            Err(other) => panic!("expected a prompt write timeout, got {other}"),
            Ok(()) => panic!("a prompt that never reached the writer must not claim success"),
        }
        assert!(
            lock(&client.shared.writer).is_none(),
            "the writer blocked on the full queue is aborted so it cannot write the frame later"
        );
        assert!(client.is_closed(), "the wedged transport is torn down");
        filling.abort();
    }

    #[tokio::test(start_paused = true)]
    async fn a_reader_reply_under_a_full_writer_queue_times_out_instead_of_blocking() {
        let workspace = tempfile::tempdir().expect("tempdir");
        std::fs::write(workspace.path().join("hello.txt"), "hi there").expect("write");
        // A tiny stdin that nobody drains: the writer blocks on its first frame
        // and the queue behind it fills.
        let (client_write, agent_read) = tokio::io::duplex(64);
        let (agent_write, client_read) = tokio::io::duplex(4_096);
        let client = Arc::new(AcpClient::start(
            config(workspace.path()),
            std::env::temp_dir(),
            client_read,
            client_write,
            None,
            StderrRing::new(),
        ));
        let mut agent = FakeAgent {
            reader: BufReader::new(agent_read),
            writer: agent_write,
        };

        let sender = lock(&client.shared.stdin_tx).clone().expect("writer");
        sender
            .try_send(OutgoingFrame {
                frame: json!({
                    "jsonrpc": "2.0",
                    "method": "test/noop",
                    "params": {"pad": "x".repeat(4_096)},
                }),
                written: None,
            })
            .expect("the first frame fits");
        for _ in 0..1_000 {
            if sender.capacity() == FRAME_CHANNEL_CAPACITY {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            sender.capacity(),
            FRAME_CHANNEL_CAPACITY,
            "the writer took the frame and is blocked writing it"
        );
        while sender
            .try_send(OutgoingFrame {
                frame: json!({"jsonrpc": "2.0", "method": "test/noop"}),
                written: None,
            })
            .is_ok()
        {}
        assert_eq!(sender.capacity(), 0, "the writer queue is full");

        // The agent asks for a file. The reader must answer through the same
        // bounded queue, so a full queue tears the transport down instead of
        // parking the reader forever.
        agent
            .request(
                json!("fs-1"),
                "fs/read_text_file",
                json!({"sessionId": "s", "path": workspace.path().join("hello.txt")}),
            )
            .await;
        for _ in 0..(PROMPT_WRITE_TIMEOUT.as_secs() as usize + 2) {
            tokio::time::sleep(Duration::from_secs(1)).await;
            if client.is_closed() {
                break;
            }
        }
        assert!(
            client.is_closed(),
            "a reader reply that cannot be queued must not block the reader forever"
        );
        assert!(
            lock(&client.shared.writer).is_none(),
            "the blocked writer is aborted so the reply cannot slip out later"
        );
        assert!(
            lock(&client.shared.stdin_tx).is_none(),
            "later frames are refused instead of queued for a dead pipe"
        );
    }

    /// A Stop's or a shutdown's `cancelled` answers share one short deadline
    /// for being queued and written. A writer queue that stays full (the agent
    /// stopped reading) gives up within it, not a write timeout per answer,
    /// and the stuck transport is torn down so nothing is written late.
    #[tokio::test(start_paused = true)]
    async fn cancelled_answers_under_a_full_writer_queue_share_one_deadline() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client_write, _agent_read) = tokio::io::duplex(64);
        let (_agent_write, client_read) = tokio::io::duplex(4_096);
        let client = AcpClient::start(
            config(workspace.path()),
            std::env::temp_dir(),
            client_read,
            client_write,
            None,
            StderrRing::new(),
        );

        let sender = lock(&client.shared.stdin_tx).clone().expect("writer");
        sender
            .try_send(OutgoingFrame {
                frame: json!({
                    "jsonrpc": "2.0",
                    "method": "test/noop",
                    "params": {"pad": "x".repeat(4_096)},
                }),
                written: None,
            })
            .expect("the first frame fits");
        for _ in 0..1_000 {
            if sender.capacity() == FRAME_CHANNEL_CAPACITY {
                break;
            }
            tokio::task::yield_now().await;
        }
        while sender
            .try_send(OutgoingFrame {
                frame: json!({"jsonrpc": "2.0", "method": "test/noop"}),
                written: None,
            })
            .is_ok()
        {}
        assert_eq!(sender.capacity(), 0, "the writer queue is full");
        drop(sender);

        let started = tokio::time::Instant::now();
        let outcome = client
            .cancel_permissions(&[json!(1), json!(2), json!(3)], true)
            .await;
        assert!(
            started.elapsed() <= CANCEL_ANSWER_GRACE + Duration::from_millis(100),
            "waited {:?}",
            started.elapsed()
        );
        assert!(
            matches!(outcome, Err(AcpError::Timeout { .. })),
            "{outcome:?}"
        );
        assert!(client.is_closed(), "the stuck transport is torn down");
        assert!(
            lock(&client.shared.writer).is_none(),
            "the blocked writer is aborted so the answers cannot slip out later"
        );
    }

    /// A shutdown's flush gives up on a writer that is stuck writing (its
    /// queue has room, but the agent reads nothing) at the same deadline.
    #[tokio::test(start_paused = true)]
    async fn a_flush_behind_a_stuck_write_gives_up_at_the_deadline() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client_write, _agent_read) = tokio::io::duplex(64);
        let (_agent_write, client_read) = tokio::io::duplex(4_096);
        let client = AcpClient::start(
            config(workspace.path()),
            std::env::temp_dir(),
            client_read,
            client_write,
            None,
            StderrRing::new(),
        );
        let started = tokio::time::Instant::now();
        let outcome = client.cancel_permissions(&[json!(7)], true).await;
        assert!(
            started.elapsed() <= CANCEL_ANSWER_GRACE + Duration::from_millis(100),
            "waited {:?}",
            started.elapsed()
        );
        assert!(
            matches!(outcome, Err(AcpError::Timeout { .. })),
            "{outcome:?}"
        );
        assert!(client.is_closed(), "the stuck transport is torn down");
    }

    /// A writer whose stdin refuses every frame, like a pipe whose reader died.
    struct BrokenWriter;
    impl AsyncWrite for BrokenWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "the agent's stdin is gone",
            )))
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A writer that takes a frame and never finishes writing it.
    struct StalledWriter;
    impl AsyncWrite for StalledWriter {
        fn poll_write(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &[u8],
        ) -> std::task::Poll<std::io::Result<usize>> {
            std::task::Poll::Pending
        }

        fn poll_flush(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }

        fn poll_shutdown(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Ok(()))
        }
    }

    /// A reader whose stdout fails instead of ending, like a pipe that broke
    /// mid-frame.
    struct BrokenReader;
    impl AsyncRead for BrokenReader {
        fn poll_read(
            self: std::pin::Pin<&mut Self>,
            _cx: &mut std::task::Context<'_>,
            _buf: &mut tokio::io::ReadBuf<'_>,
        ) -> std::task::Poll<std::io::Result<()>> {
            std::task::Poll::Ready(Err(std::io::Error::new(
                std::io::ErrorKind::BrokenPipe,
                "the agent's stdout is gone",
            )))
        }
    }

    /// A prompt whose frame its writer drops (the writer exited before it
    /// acknowledged the flush) has no reply coming: the transport is torn down
    /// rather than left open behind the error.
    #[tokio::test]
    async fn a_dropped_prompt_write_tears_the_transport_down() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (agent_write, client_read) = tokio::io::duplex(64);
        let client = Arc::new(AcpClient::start_for_test(
            config(workspace.path()),
            client_read,
            StalledWriter,
        ));
        let _agent_write = agent_write;
        let _events = client.take_events().expect("events");

        let prompting = client.clone();
        let prompt = tokio::spawn(async move {
            prompting
                .start_prompt("s-1", &[PromptContent::text("ping")])
                .await
                .map(|_| ())
        });
        let sender = lock(&client.shared.stdin_tx).clone().expect("writer");
        // The prompt is registered and its frame queued; the writer then takes
        // the frame and is stuck writing it, so the caller waits for the flush
        // acknowledgement.
        for _ in 0..1_000 {
            if !lock(&client.shared.pending).is_empty() {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert!(
            !lock(&client.shared.pending).is_empty(),
            "the prompt write was enqueued"
        );
        for _ in 0..1_000 {
            if sender.capacity() == FRAME_CHANNEL_CAPACITY {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            sender.capacity(),
            FRAME_CHANNEL_CAPACITY,
            "the writer took the prompt frame"
        );

        // The writer dies without acknowledging the frame it held.
        lock(&client.shared.writer).take().expect("writer").abort();
        let outcome = tokio::time::timeout(Duration::from_secs(5), prompt)
            .await
            .expect("the dropped write returns instead of waiting for its deadline")
            .expect("prompt task");
        match outcome {
            Err(AcpError::Closed { message, .. }) => {
                assert_eq!(
                    message,
                    "the ACP writer exited before the request was written"
                );
            }
            other => panic!("expected a closed transport, got {other:?}"),
        }
        assert!(
            client.is_closed(),
            "no reply can come from a frame its writer dropped"
        );
        assert!(
            client.cancel("s-1").await.is_err(),
            "later frames are refused instead of queued for a dead writer"
        );
    }

    /// A request that passed its closed check just before the reader drained
    /// the pending map must be rejected, not registered after the drain where no
    /// reply can ever wake it.
    #[tokio::test]
    async fn a_request_registered_during_teardown_is_rejected() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (agent_write, client_read) = tokio::io::duplex(64);
        let client = Arc::new(AcpClient::start_for_test(
            config(workspace.path()),
            client_read,
            tokio::io::sink(),
        ));
        let _agent_write = agent_write;
        let _events = client.take_events().expect("events");

        let pause = Arc::new(RegistrationPause::default());
        *lock(&client.shared.registration_pause) = Some(Arc::clone(&pause));
        let calling = {
            let client = Arc::clone(&client);
            tokio::spawn(async move { client.call("test/ping", json!({}), None).await })
        };
        pause.reached.notified().await;

        // The reader's final drain happens while the request is parked: it
        // closes the transport and empties the pending map.
        client.shared.health.close();
        fail_pending(
            &client.shared,
            AcpError::Closed {
                message: "the ACP agent stdout closed".into(),
                kind: TransportCloseKind::Eof,
            },
        );
        pause.resume.notify_one();

        let outcome = tokio::time::timeout(Duration::from_secs(2), calling)
            .await
            .expect("registration must not wait for a reply no reader can deliver")
            .expect("call task");
        match outcome {
            Err(AcpError::Closed { .. }) => {}
            other => panic!("expected a closed transport, got {other:?}"),
        }
        assert!(
            lock(&client.shared.pending).is_empty(),
            "the request was not registered after the drain"
        );
        client.shutdown().await.expect("shutdown");
    }

    /// The close kind a request is rejected with is the one the transport
    /// observed: the reader's EOF is not a write failure.
    #[tokio::test]
    async fn a_request_after_a_reader_eof_reports_the_eof() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (agent_write, client_read) = tokio::io::duplex(64);
        let client =
            AcpClient::start_for_test(config(workspace.path()), client_read, tokio::io::sink());
        let mut events = client.take_events().expect("events");
        // The agent's stdout ends; the reader closes the transport for it.
        drop(agent_write);
        let kind = loop {
            let event = events.recv().await.expect("the reader reports its close");
            if let AcpEvent::Closed { kind, .. } = event {
                break kind;
            }
        };
        assert_eq!(
            kind,
            TransportCloseKind::Eof,
            "the close event carries the EOF the reader observed"
        );

        match client.call("test/ping", json!({}), None).await {
            Err(AcpError::Closed { kind, .. }) => assert_eq!(
                kind,
                TransportCloseKind::Eof,
                "the rejection keeps the close the reader observed"
            ),
            other => panic!("expected the observed EOF, got {other:?}"),
        }
    }

    /// A failed stdout read is reported as a read, not as the stdout ending: a
    /// request after it keeps the close the reader observed.
    #[tokio::test]
    async fn a_request_after_a_reader_error_reports_the_read() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let client =
            AcpClient::start_for_test(config(workspace.path()), BrokenReader, tokio::io::sink());
        let mut events = client.take_events().expect("events");
        let kind = loop {
            let event = events.recv().await.expect("the reader reports its close");
            if let AcpEvent::Closed { kind, .. } = event {
                break kind;
            }
        };
        assert_eq!(
            kind,
            TransportCloseKind::Read,
            "the close event carries the failed read the reader observed"
        );

        match client.call("test/ping", json!({}), None).await {
            Err(AcpError::Closed { kind, .. }) => assert_eq!(
                kind,
                TransportCloseKind::Read,
                "the rejection keeps the close the reader observed"
            ),
            other => panic!("expected the observed read error, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_writer_io_error_reports_the_client_closed() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (agent_write, client_read) = tokio::io::duplex(64);
        let client = AcpClient::start_for_test(config(workspace.path()), client_read, BrokenWriter);
        let _agent_write = agent_write;
        let mut events = client.take_events().expect("events");

        // The frame is enqueued; the writer fails on it. The failure is a dead
        // transport, not a session that merely had one bad prompt.
        let _ = client.cancel("s-1").await;
        let event = events.recv().await.expect("event");
        assert!(
            matches!(event, AcpEvent::TransportClosed { .. }),
            "the write failure is reported as the transport death it is: {event:?}"
        );
        assert!(
            client.is_closed(),
            "a half-written transport reports itself closed so the daemon detaches it"
        );
        assert!(
            client.cancel("s-1").await.is_err(),
            "later frames are refused instead of queued for a dead pipe"
        );
        client
            .shutdown()
            .await
            .expect("shutting down a dead writer is not an error");
    }

    /// A tracked write that fails carries the writer's own I/O error into the
    /// caller's error, instead of a generic "the writer exited".
    #[tokio::test]
    async fn a_tracked_write_failure_keeps_the_writer_io_error() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (agent_write, client_read) = tokio::io::duplex(64);
        let stderr = StderrRing::new();
        stderr.push("agy-fixture: closing stdin before the next prompt");
        let client = AcpClient::start(
            config(workspace.path()),
            workspace.path().to_path_buf(),
            client_read,
            BrokenWriter,
            None,
            stderr,
        );
        let _agent_write = agent_write;
        let _events = client.take_events().expect("events");

        let error = match client
            .start_prompt("s-1", &[PromptContent::text("ping")])
            .await
        {
            Ok(_) => panic!("the write failed, so the prompt cannot be pending"),
            Err(error) => error,
        };
        match error {
            AcpError::Closed { message, .. } => assert!(
                message.contains("the agent's stdin is gone"),
                "the writer's I/O error is kept: {message}"
            ),
            other => panic!("expected a closed transport, got {other:?}"),
        }
        assert!(
            client
                .stderr_tail()
                .contains("closing stdin before the next prompt"),
            "the agent's stderr stays available for the one failure row"
        );
        assert!(client.is_closed(), "the failed write closed the transport");
    }

    /// A writer I/O error closes the client and kills the agent before it wakes
    /// a waiting caller: an agent that closed stdin but stayed alive must not
    /// survive, and the daemon must never see an open client behind the error.
    #[cfg(unix)]
    #[tokio::test]
    async fn a_writer_io_error_closes_the_client_and_kills_the_agent() {
        let workspace = tempfile::tempdir().expect("tempdir");
        // The agent closes its own stdin but keeps running, so the client's
        // next write fails as a broken pipe while the process is still alive.
        let config =
            AcpClientConfig::new("/bin/sh", workspace.path()).args(["-c", "exec 0<&-; sleep 30"]);
        let client = AcpClient::spawn(config).expect("spawn the agent");
        let pid = client.pid().expect("a child process");
        let _events = client.take_events().expect("events");

        // Early frames fit in the pipe buffer, so keep writing until the shell
        // has closed stdin and the writer sees the failure.
        let mut failed = false;
        for _ in 0..200 {
            if client
                .start_prompt("s-1", &[PromptContent::text("ping")])
                .await
                .is_err()
            {
                failed = true;
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(failed, "the writer must notice the closed stdin");
        assert!(
            client.is_closed(),
            "the client is already closed when the caller sees the error"
        );

        // The process group is killed, not just the pipe abandoned.
        let gone = tokio::time::timeout(Duration::from_secs(5), async {
            loop {
                // SAFETY: signal 0 only probes whether the process exists.
                if unsafe { libc::kill(pid as libc::pid_t, 0) } != 0 {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(20)).await;
            }
        })
        .await;
        assert!(
            gone.is_ok(),
            "the agent process is gone after the writer I/O error"
        );
        client.shutdown().await.expect("shutdown");
    }

    #[tokio::test(start_paused = true)]
    async fn a_stop_with_a_full_writer_queue_returns_within_the_deadline() {
        let workspace = tempfile::tempdir().expect("tempdir");
        // A tiny stdin buffer that nobody drains, so the writer blocks on its
        // first frame and the queue behind it fills.
        let (client_write, _agent_read) = tokio::io::duplex(64);
        let (agent_write, client_read) = tokio::io::duplex(64);
        let client = Arc::new(AcpClient::start(
            config(workspace.path()),
            std::env::temp_dir(),
            client_read,
            client_write,
            None,
            StderrRing::new(),
        ));
        let _agent_write = agent_write;

        let sender = lock(&client.shared.stdin_tx).clone().expect("writer");
        // One frame larger than the pipe: the writer takes it, blocks writing,
        // and stops draining the queue behind it.
        sender
            .try_send(OutgoingFrame {
                frame: json!({
                    "jsonrpc": "2.0",
                    "method": "test/noop",
                    "params": {"pad": "x".repeat(4_096)},
                }),
                written: None,
            })
            .expect("the first frame fits");
        for _ in 0..1_000 {
            if sender.capacity() == FRAME_CHANNEL_CAPACITY {
                break;
            }
            tokio::task::yield_now().await;
        }
        assert_eq!(
            sender.capacity(),
            FRAME_CHANNEL_CAPACITY,
            "the writer took the frame and is blocked writing it"
        );
        while sender
            .try_send(OutgoingFrame {
                frame: json!({"jsonrpc": "2.0", "method": "test/noop"}),
                written: None,
            })
            .is_ok()
        {}
        assert_eq!(sender.capacity(), 0, "the writer queue is full");

        let stop_client = Arc::clone(&client);
        let stop = tokio::spawn(async move { stop_client.cancel("s-1").await });
        let outcome = tokio::time::timeout(Duration::from_secs(30), stop)
            .await
            .expect("a Stop must not wait for a full writer queue")
            .expect("stop task");
        match outcome {
            Err(AcpError::Timeout { method, seconds }) => {
                assert_eq!(method, "session/cancel");
                assert_eq!(seconds, PROMPT_WRITE_TIMEOUT.as_secs());
            }
            Err(other) => panic!("expected a cancel write timeout, got {other}"),
            Ok(()) => panic!("a cancel that never reached the writer must not claim success"),
        }
        assert!(
            lock(&client.shared.writer).is_none(),
            "the blocked writer is aborted so the cancel cannot slip out later"
        );
        assert!(client.is_closed(), "the wedged transport is torn down");
    }

    #[tokio::test]
    async fn a_prompt_started_before_a_cancel_reaches_the_agent_first() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut agent) = fake_pair(config(workspace.path()));
        let agent_task = tokio::spawn(async move {
            let prompt = agent.next().await;
            assert_eq!(prompt["method"], "session/prompt");
            let cancel = agent.next().await;
            assert_eq!(cancel["method"], "session/cancel");
            agent
                .reply(prompt["id"].clone(), json!({"stopReason": "cancelled"}))
                .await;
        });

        let pending = client
            .start_prompt("s-1", &[PromptContent::text("ping")])
            .await
            .expect("the prompt is flushed before this returns");
        client.cancel("s-1").await.expect("cancel");
        let result = pending.wait().await.expect("prompt result");
        assert!(result.cancelled());

        agent_task.await.expect("agent");
        client.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn inbound_fs_requests_are_scoped_to_the_workspace() {
        let workspace = tempfile::tempdir().expect("tempdir");
        std::fs::write(workspace.path().join("hello.txt"), "hi there\n").expect("write");
        let (client, mut agent) = fake_pair(config(workspace.path()));

        let workspace_path = workspace.path().to_path_buf();
        let agent_task = tokio::spawn(async move {
            let request = agent.next().await;
            agent
                .reply(request["id"].clone(), json!({"protocolVersion": 1}))
                .await;

            agent
                .request(
                    json!("fs-1"),
                    "fs/read_text_file",
                    json!({"sessionId": "s", "path": workspace_path.join("hello.txt")}),
                )
                .await;
            let response = agent.next().await;
            assert_eq!(response["id"], "fs-1");
            assert_eq!(response["result"]["content"], "hi there\n");

            agent
                .request(
                    json!("fs-2"),
                    "fs/read_text_file",
                    json!({"sessionId": "s", "path": "/etc/passwd"}),
                )
                .await;
            let response = agent.next().await;
            assert_eq!(response["id"], "fs-2");
            assert!(
                response["error"]["message"]
                    .as_str()
                    .is_some_and(|text| { text.contains("outside the session workspace") })
            );
        });

        client.initialize().await.expect("initialize");
        agent_task.await.expect("agent");
        client.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn permission_requests_are_surfaced_and_can_be_answered() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut agent) = fake_pair(config(workspace.path()));
        let mut events = client.take_events().expect("events");

        let agent_task = tokio::spawn(async move {
            let request = agent.next().await;
            agent
                .reply(request["id"].clone(), json!({"protocolVersion": 1}))
                .await;

            agent
                .request(
                    json!("perm-1"),
                    "session/request_permission",
                    json!({
                        "sessionId": "s",
                        "toolCall": {"toolCallId": "t-1", "title": "run it", "kind": "execute"},
                        "options": [
                            {"optionId": "allow", "name": "Allow", "kind": "allow_once"},
                            {"optionId": "deny", "name": "Deny", "kind": "reject_once"}
                        ]
                    }),
                )
                .await;
            let response = agent.next().await;
            assert_eq!(response["id"], "perm-1");
            assert_eq!(response["result"]["outcome"]["outcome"], "selected");
            assert_eq!(response["result"]["outcome"]["optionId"], "allow");
        });

        client.initialize().await.expect("initialize");
        let event = events.recv().await.expect("permission event");
        let (request_id, request) = match event {
            AcpEvent::PermissionRequest {
                request_id,
                request,
                ..
            } => (request_id, request),
            other => panic!("unexpected event {other:?}"),
        };
        assert_eq!(request.session_id, "s");
        assert_eq!(request.tool_call.expect("tool call").tool_call_id, "t-1");
        assert_eq!(request.options[0].option_id, "allow");

        client
            .respond_permission(&request_id, Some("allow"))
            .await
            .expect("respond");
        agent_task.await.expect("agent");
        client.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn cancel_is_a_notification() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut agent) = fake_pair(config(workspace.path()));
        let agent_task = tokio::spawn(async move {
            let request = agent.next().await;
            agent
                .reply(request["id"].clone(), json!({"protocolVersion": 1}))
                .await;
            let frame = agent.next().await;
            assert_eq!(frame["method"], "session/cancel");
            assert_eq!(frame["params"]["sessionId"], "s-1");
            assert!(frame.get("id").is_none());
        });

        client.initialize().await.expect("initialize");
        client.cancel("s-1").await.expect("cancel");
        agent_task.await.expect("agent");
        client.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn json_rpc_errors_surface_with_code_and_message() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut agent) = fake_pair(config(workspace.path()));
        let agent_task = tokio::spawn(async move {
            let request = agent.next().await;
            agent
                .error(request["id"].clone(), -32601, "no such method")
                .await;
        });

        let error = client.initialize().await.expect_err("initialize must fail");
        match error {
            AcpError::Rpc { code, message, .. } => {
                assert_eq!(code, -32601);
                assert_eq!(message, "no such method");
            }
            other => panic!("unexpected error {other:?}"),
        }
        agent_task.await.expect("agent");
        client.shutdown().await.expect("shutdown");
    }

    #[tokio::test]
    async fn jsonrpc_errors_are_returned_to_the_caller() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let (client, mut agent) = fake_pair(config(workspace.path()));
        let agent_task = tokio::spawn(async move {
            let request = agent.next().await;
            agent
                .error(request["id"].clone(), -32601, "method not found")
                .await;
        });

        let error = client.initialize().await.expect_err("initialize must fail");
        match error {
            AcpError::Rpc {
                code,
                message,
                data,
                ..
            } => {
                assert_eq!(code, -32601);
                assert_eq!(message, "method not found");
                assert!(data.is_none());
            }
            other => panic!("unexpected error {other:?}"),
        }
        agent_task.await.expect("agent");
        client.shutdown().await.expect("shutdown");
    }

    /// A reply that reached the pipe before the agent exited is never lost.
    ///
    /// A real peer answers and exits at once: the newline-terminated reply is
    /// already in the child's stdout when the supervisor reaps the process.
    /// The supervisor used to close the transport and fail every pending call
    /// before the reader had drained that reply, so an answered request was
    /// settled with the exit error. The reader owns that order now: the
    /// supervisor waits, bounded, for it to reach EOF before failing what is
    /// still pending.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_reply_written_before_the_exit_resolves_instead_of_failing() {
        let workspace = tempfile::tempdir().expect("tempdir");
        // The peer answers the first frame it reads with a well-formed
        // `initialize` reply (the client's first request always uses id 1)
        // and exits immediately, without waiting for anything else.
        let config = AcpClientConfig::new("/bin/sh", workspace.path()).args([
            "-c",
            "read -r line; printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1,\"agentInfo\":{\"name\":\"Exit Peer\"}}}'; exit 0",
        ]);
        for run in 0..100 {
            let client = AcpClient::spawn(config.clone()).expect("spawn the agent");
            let _events = client.take_events().expect("events");
            let info = client
                .initialize()
                .await
                .unwrap_or_else(|error| panic!("run {run}: the reply was lost: {error:?}"));
            assert_eq!(info.agent_name, "Exit Peer", "run {run}");
            client.shutdown().await.expect("shutdown");
        }
    }

    /// A reply behind a full event queue still resolves.
    ///
    /// A real agent can stream more updates than the consumer has read when its
    /// reply lands. The reader used to block on the 17th update of a 16-slot
    /// queue, so the supervisor's bounded exit wait aborted it before it read
    /// the reply already in the pipe: an answered request failed with
    /// `Closed { kind: Exit }`. Delivery may lag; it may never decide whether a
    /// request was answered.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_reply_behind_a_full_event_queue_still_resolves() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let mut frames = String::new();
        for index in 0..40 {
            frames.push_str(&format!(
                "{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-1\",\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"update {index}\"}}}}}}}}\n"
            ));
        }
        frames.push_str(
            "{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{\"protocolVersion\":1,\"agentInfo\":{\"name\":\"Busy Peer\"}}}\n",
        );
        // The peer answers the first frame it reads with 40 updates and then
        // its reply, and exits without waiting for anything else.
        let script = format!("read -r line; printf '%s' '{frames}'; exit 0");
        let mut config =
            AcpClientConfig::new("/bin/sh", workspace.path()).args(["-c", script.as_str()]);
        // The review's shape: 17 updates must not stall a 16-slot queue.
        config.event_capacity = 16;
        for run in 0..20 {
            let client = AcpClient::spawn(config.clone()).expect("spawn the agent");
            // The test never reads these: the queue fills and stays full.
            let _events = client.take_events().expect("events");
            let info = client
                .initialize()
                .await
                .unwrap_or_else(|error| panic!("run {run}: the reply was lost: {error:?}"));
            assert_eq!(info.agent_name, "Busy Peer", "run {run}");
            client.shutdown().await.expect("shutdown");
        }
    }

    /// A chatty agent cannot grow the reader's queue past its bound.
    ///
    /// The reader publishes into its own queue so a slow consumer can never
    /// park it before it reads the reply behind the updates. That queue used to
    /// be unbounded, so an agent that streams faster than the bridge drains grew
    /// memory without limit. Ordinary updates are now capped at four session
    /// queues and the excess is dropped. The consumer here never reads, so both
    /// the session channel and the reader's queue stay full for the whole flood.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_chatty_agent_cannot_grow_a_stalled_consumers_queue() {
        const FLOOD: usize = 5_000;
        let workspace = tempfile::tempdir().expect("tempdir");
        let mut config = flooding_peer(workspace.path(), FLOOD, "");
        config.event_capacity = 16;
        let client = AcpClient::spawn(config.clone()).expect("spawn the agent");
        // The test never reads these: the session queue and the reader queue
        // stay full, so anything the reader kept beyond its bound would show.
        let _events = client.take_events().expect("events");
        let info = client.initialize().await.expect("initialize");
        assert_eq!(info.agent_name, "Flood Peer");
        assert!(
            client
                .wait_for_exit(Duration::from_secs(30))
                .await
                .is_some(),
            "the flooding peer never exited"
        );

        let cap = reader_queue_capacity(&config);
        let queued = client.shared.queued_updates.load(Ordering::SeqCst);
        let dropped = client.shared.dropped_updates.load(Ordering::SeqCst);
        let published = client.shared.reader_published.load(Ordering::SeqCst);
        assert!(
            queued <= cap,
            "the reader queue grew past its bound: {queued} > {cap}"
        );
        assert!(dropped > 0, "a 5,000-update flood dropped nothing");
        assert!(
            published <= (config.event_capacity.max(16) + cap + 8) as u64,
            "more events were queued than the reader's and session's bounds allow: {published}"
        );
    }

    /// An exit behind a full reader queue is still delivered first.
    ///
    /// The close and exit reports take the reserved path: they are never
    /// dropped and never wait behind the update queue. The consumer reads
    /// nothing until the agent is gone, so a full session channel plus a full
    /// reader queue stand between the consumer and the exit. The exit must still
    /// arrive after at most one session queue of already-delivered updates, not
    /// behind the four queues of updates the reader is holding.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn an_exit_behind_a_full_reader_queue_is_still_delivered() {
        const FLOOD: usize = 5_000;
        let workspace = tempfile::tempdir().expect("tempdir");
        let mut config = flooding_peer(workspace.path(), FLOOD, "");
        config.event_capacity = 16;
        let client = AcpClient::spawn(config.clone()).expect("spawn the agent");
        let mut events = client.take_events().expect("events");
        let info = client.initialize().await.expect("initialize");
        assert_eq!(info.agent_name, "Flood Peer");
        wait_for_exit_published(&client).await;
        assert!(
            client.shared.dropped_updates.load(Ordering::SeqCst) > 0,
            "the queue never overflowed, so this proves nothing"
        );

        let mut seen = 0usize;
        let exited = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await {
                    Some(AcpEvent::Exited { .. }) => return true,
                    Some(_) => seen += 1,
                    None => return false,
                }
            }
        })
        .await
        .expect("the exit report never reached a consumer behind the flood");
        assert!(exited, "the event stream ended before the exit report");
        assert!(
            seen <= config.event_capacity.max(16) + 4,
            "the exit report waited behind {seen} updates instead of taking the \
             reserved path"
        );
    }

    /// A permission request at the back of a flood is delivered first too.
    ///
    /// The request is written after 5,000 updates, with no consumer reading.
    /// Without the reserved path it would sit behind the session channel and the
    /// reader queue (about eighty updates); with it, it arrives after at most
    /// the one session queue already delivered into the channel.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_permission_request_behind_a_flood_is_delivered_first() {
        const FLOOD: usize = 5_000;
        let workspace = tempfile::tempdir().expect("tempdir");
        let tail = "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"s-1\"}}';";
        let mut config = flooding_peer(workspace.path(), FLOOD, tail);
        config.event_capacity = 16;
        let client = AcpClient::spawn(config.clone()).expect("spawn the agent");
        let mut events = client.take_events().expect("events");
        let info = client.initialize().await.expect("initialize");
        assert_eq!(info.agent_name, "Flood Peer");
        wait_for_exit_published(&client).await;
        assert!(
            client.shared.dropped_updates.load(Ordering::SeqCst) > 0,
            "the queue never overflowed, so this proves nothing"
        );

        let mut seen = 0usize;
        let asked = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await {
                    Some(AcpEvent::PermissionRequest { .. }) => return true,
                    Some(_) => seen += 1,
                    None => return false,
                }
            }
        })
        .await
        .expect("the permission request never reached a consumer behind the flood");
        assert!(
            asked,
            "the event stream ended before the permission request"
        );
        assert!(
            seen <= config.event_capacity.max(16) + 4,
            "the permission request waited behind {seen} updates instead of \
             taking the reserved path"
        );
    }

    /// A permission flood does not delay the exit report.
    ///
    /// The agent asks 5,000 times and then exits. The requests are bounded, but
    /// the exit must never wait behind the backlog: it is on its own terminal
    /// lane and is delivered as soon as there is room.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_permission_flood_does_not_delay_an_exit() {
        const FLOOD: usize = 5_000;
        let workspace = tempfile::tempdir().expect("tempdir");
        let request = "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"s-1\"}}';";
        let body = format!("i=0; while [ \"$i\" -lt {FLOOD} ]; do {request} i=$((i+1)); done;");
        let mut config = peer_after_initialize(workspace.path(), &body);
        config.event_capacity = 16;
        let client = AcpClient::spawn(config.clone()).expect("spawn the agent");
        let mut events = client.take_events().expect("events");
        let info = client.initialize().await.expect("initialize");
        assert_eq!(info.agent_name, "Flood Peer");
        wait_for_exit_published(&client).await;
        assert!(
            client.shared.dropped_permissions.load(Ordering::SeqCst) > 0,
            "a 5,000-request flood dropped nothing"
        );
        assert!(
            client.shared.queued_permissions.load(Ordering::SeqCst) <= RESERVED_QUEUE_CAPACITY,
            "the permission queue grew past its bound: {}",
            client.shared.queued_permissions.load(Ordering::SeqCst)
        );

        let mut asked = 0usize;
        let exited = tokio::time::timeout(Duration::from_secs(30), async {
            loop {
                match events.recv().await {
                    Some(AcpEvent::Exited { .. }) => return true,
                    Some(AcpEvent::PermissionRequest { .. }) => asked += 1,
                    Some(_) => {}
                    None => return false,
                }
            }
        })
        .await
        .expect("the exit report never reached a consumer behind the permission flood");
        assert!(exited, "the event stream ended before the exit report");
        assert!(
            asked <= RESERVED_QUEUE_CAPACITY + 4,
            "the exit report waited behind {asked} permission requests"
        );
    }

    /// A permission request the reserved queue refuses is still answered.
    ///
    /// The reserved queue bounds how many handshakes may wait. A request past
    /// that bound used to be dropped silently, so the agent blocked on an id no
    /// one would ever answer and the turn hung. Every request must now get
    /// exactly one reply: the bridge answers the ones it is handed, and the
    /// reader itself answers the ones the queue refused with the protocol's
    /// cancellation outcome.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn every_permission_request_is_answered_even_past_the_reserved_bound() {
        const FLOOD: usize = 5_000;
        let workspace = tempfile::tempdir().expect("tempdir");
        let replies = workspace.path().join("permission-replies.jsonl");
        let replies_arg = replies.to_str().expect("utf-8 path").to_string();
        // The peer answers `initialize`, then drains every frame the client
        // writes into `replies` while it asks FLOOD times with a unique id. It
        // stops once every reply is in, or after a quiet second, so a missing
        // reply ends the wait instead of hanging the test.
        let script = format!(
            "read -r line; \
             printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1,\"agentInfo\":{{\"name\":\"Flood Peer\"}}}}}}'; \
             : > '{replies_arg}'; \
             exec 3<&0; \
             ( while IFS= read -r line <&3; do printf '%s\\n' \"$line\" >> '{replies_arg}'; done ) & \
             drainer=$!; \
             i=0; while [ \"$i\" -lt {FLOOD} ]; do \
               printf '%s\\n' \"{{\\\"jsonrpc\\\":\\\"2.0\\\",\\\"id\\\":$i,\\\"method\\\":\\\"session/request_permission\\\",\\\"params\\\":{{\\\"sessionId\\\":\\\"s-1\\\"}}}}\"; \
               i=$((i+1)); \
             done; \
             last=-1; quiet=0; \
             while [ \"$quiet\" -lt 20 ]; do \
               lines=$(wc -l < '{replies_arg}'); \
               if [ \"$lines\" -ge {FLOOD} ]; then break; fi; \
               if [ \"$lines\" -eq \"$last\" ]; then quiet=$((quiet+1)); else quiet=0; last=$lines; fi; \
               sleep 0.05; \
             done; \
             kill \"$drainer\" 2>/dev/null; \
             exit 0"
        );
        let mut config =
            AcpClientConfig::new("/bin/sh", workspace.path()).args(["-c", script.as_str()]);
        config.event_capacity = 16;
        let client = AcpClient::spawn(config).expect("spawn the agent");
        let mut events = client.take_events().expect("events");
        let info = client.initialize().await.expect("initialize");
        assert_eq!(info.agent_name, "Flood Peer");

        // The bridge answers every handshake it is handed, which is what the
        // real adapter does. The requests the queue dropped never reach it, so
        // only the reader can answer those.
        let consumer = {
            let client = client.clone();
            tokio::spawn(async move {
                let mut answered = 0usize;
                while let Some(event) = events.recv().await {
                    match event {
                        AcpEvent::PermissionRequest { request_id, .. } => {
                            client
                                .respond_permission(&request_id, None)
                                .await
                                .expect("answer a delivered permission request");
                            answered += 1;
                        }
                        // The peer exits once every request is answered, so the
                        // exit report ends the consumer; the event stream only
                        // closes when the client itself is dropped.
                        AcpEvent::Exited { .. } => break,
                        _ => {}
                    }
                }
                answered
            })
        };

        wait_for_exit_published(&client).await;
        assert!(
            client.shared.dropped_permissions.load(Ordering::SeqCst) > 0,
            "a 5,000-request flood dropped nothing, so this proves nothing"
        );
        assert!(
            client.shared.queued_permissions.load(Ordering::SeqCst) <= RESERVED_QUEUE_CAPACITY,
            "the permission queue grew past its bound: {}",
            client.shared.queued_permissions.load(Ordering::SeqCst)
        );
        client.shutdown().await.expect("shutdown");
        let answered = consumer.await.expect("consumer");

        let mut replies_by_id: BTreeMap<i64, usize> = BTreeMap::new();
        let text = std::fs::read_to_string(&replies).expect("the peer's replies");
        for line in text.lines() {
            let frame: Value = serde_json::from_str(line).expect("a reply frame");
            let id = frame.get("id").and_then(Value::as_i64).expect("a reply id");
            *replies_by_id.entry(id).or_default() += 1;
        }
        let unanswered: Vec<i64> = (0..FLOOD as i64)
            .filter(|id| !replies_by_id.contains_key(id))
            .collect();
        assert!(
            unanswered.is_empty(),
            "{} permission requests were never answered (delivered: {answered}); first: {:?}",
            unanswered.len(),
            &unanswered[..unanswered.len().min(8)]
        );
        let duplicated: Vec<(i64, usize)> = replies_by_id
            .iter()
            .filter(|(_, count)| **count != 1)
            .map(|(id, count)| (*id, *count))
            .collect();
        assert!(
            duplicated.is_empty(),
            "a permission request got more than one reply: {duplicated:?}"
        );
    }

    /// A notification flood is bounded like the update stream.
    ///
    /// An agent that keeps sending methods this client does not normalize can
    /// stream just as fast as one that sends text. Every non-settlement event is
    /// counted against the same reader bound, so the queue stays capped and the
    /// excess is dropped.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_notification_flood_is_bounded() {
        const FLOOD: usize = 5_000;
        let workspace = tempfile::tempdir().expect("tempdir");
        let note =
            "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"method\":\"custom/note\",\"params\":{}}';";
        let body = format!("i=0; while [ \"$i\" -lt {FLOOD} ]; do {note} i=$((i+1)); done;");
        let mut config = peer_after_initialize(workspace.path(), &body);
        config.event_capacity = 16;
        let client = AcpClient::spawn(config.clone()).expect("spawn the agent");
        // The test never reads these: the reader queue stays full.
        let _events = client.take_events().expect("events");
        let info = client.initialize().await.expect("initialize");
        assert_eq!(info.agent_name, "Flood Peer");
        wait_for_exit_published(&client).await;

        let cap = reader_queue_capacity(&config);
        let queued = client.shared.queued_updates.load(Ordering::SeqCst);
        let dropped = client.shared.dropped_updates.load(Ordering::SeqCst);
        assert!(
            queued <= cap,
            "the notification queue grew past its bound: {queued} > {cap}"
        );
        assert!(dropped > 0, "a 5,000-notification flood dropped nothing");
    }

    /// A flood of unparseable stdout lines costs nothing to hold.
    ///
    /// The reader skips each line instead of queueing an event for it, and
    /// raises one failure for the whole unbroken run, so an agent that writes
    /// noise faster than the bridge drains cannot grow memory or flood the
    /// thread with rows.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_garbage_flood_is_bounded() {
        const FLOOD: usize = 5_000;
        let workspace = tempfile::tempdir().expect("tempdir");
        let garbage = "printf '%s\\n' 'not a frame {{{';";
        let body = format!("i=0; while [ \"$i\" -lt {FLOOD} ]; do {garbage} i=$((i+1)); done;");
        let mut config = peer_after_initialize(workspace.path(), &body);
        config.event_capacity = 16;
        let client = AcpClient::spawn(config.clone()).expect("spawn the agent");
        let mut events = client.take_events().expect("events");
        let info = client.initialize().await.expect("initialize");
        assert_eq!(info.agent_name, "Flood Peer");
        wait_for_exit_published(&client).await;

        let cap = reader_queue_capacity(&config);
        let queued = client.shared.queued_updates.load(Ordering::SeqCst);
        assert!(
            queued <= cap,
            "the error queue grew past its bound: {queued} > {cap}"
        );
        let mut errors = Vec::new();
        while let Ok(Some(event)) =
            tokio::time::timeout(Duration::from_millis(500), events.recv()).await
        {
            if let AcpEvent::Error { message, .. } = event {
                errors.push(message);
            }
        }
        assert_eq!(errors.len(), 1, "one failure for one run: {errors:?}");
        assert!(
            !errors[0].contains("not a frame"),
            "the agent's output is never repeated: {errors:?}"
        );
        assert_eq!(client.shared.dropped_updates.load(Ordering::SeqCst), 0);
    }

    /// Below the pressure threshold, a handshake keeps its arrival order.
    ///
    /// The agent asks for permission and then streams an update. With room in
    /// the session channel, both lanes are merged by their arrival sequence, so
    /// the request is not overtaken by the update that followed it.
    #[cfg(unix)]
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn a_permission_request_that_arrives_first_is_delivered_first() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let body = "printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"id\":2,\"method\":\"session/request_permission\",\"params\":{\"sessionId\":\"s-1\"}}'; \
                    printf '%s\\n' '{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{\"sessionId\":\"s-1\",\"update\":{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{\"type\":\"text\",\"text\":\"after\"}}}}';";
        let config = peer_after_initialize(workspace.path(), body);
        let client = AcpClient::spawn(config).expect("spawn the agent");
        let mut events = client.take_events().expect("events");
        let info = client.initialize().await.expect("initialize");
        assert_eq!(info.agent_name, "Flood Peer");

        let first = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("the first event")
            .expect("the event stream");
        assert!(
            matches!(first, AcpEvent::PermissionRequest { .. }),
            "the update overtook the permission request that arrived first: {first:?}"
        );
        let second = tokio::time::timeout(Duration::from_secs(10), events.recv())
            .await
            .expect("the second event")
            .expect("the event stream");
        assert!(
            matches!(second, AcpEvent::SessionUpdate { .. }),
            "the update did not follow its own arrival: {second:?}"
        );
        client.shutdown().await.expect("shutdown");
    }

    /// Waits until the peer has exited *and* its exit report is published.
    ///
    /// `wait_for_exit` returns as soon as the report is stored; the supervisor
    /// publishes it as an event one step later. Draining events before that
    /// would race the reserved path this test is about.
    #[cfg(unix)]
    async fn wait_for_exit_published(client: &AcpClient) {
        assert!(
            client
                .wait_for_exit(Duration::from_secs(30))
                .await
                .is_some(),
            "the flooding peer never exited"
        );
        let supervisor = { lock(&client.shared.supervisor).take() };
        if let Some(supervisor) = supervisor {
            supervisor.await.expect("the supervisor");
        }
    }

    /// A shell peer that answers the first frame, writes `count` session
    /// updates, then `tail`, then exits.
    #[cfg(unix)]
    fn flooding_peer(workspace: &std::path::Path, count: usize, tail: &str) -> AcpClientConfig {
        let flood = format!(
            "printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1,\"agentInfo\":{{\"name\":\"Flood Peer\"}}}}}}'; \
             i=0; while [ \"$i\" -lt {count} ]; do \
               printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"method\":\"session/update\",\"params\":{{\"sessionId\":\"s-1\",\"update\":{{\"sessionUpdate\":\"agent_message_chunk\",\"content\":{{\"type\":\"text\",\"text\":\"x\"}}}}}}}}'; \
               i=$((i+1)); \
             done;"
        );
        let script = format!("read -r line; {flood} {tail} exit 0");
        AcpClientConfig::new("/bin/sh", workspace).args(["-c", script.as_str()])
    }

    /// A shell peer that answers the first frame with initialize, then runs
    /// `body`, then exits.
    #[cfg(unix)]
    fn peer_after_initialize(workspace: &std::path::Path, body: &str) -> AcpClientConfig {
        let script = format!(
            "read -r line; \
             printf '%s\\n' '{{\"jsonrpc\":\"2.0\",\"id\":1,\"result\":{{\"protocolVersion\":1,\"agentInfo\":{{\"name\":\"Flood Peer\"}}}}}}'; \
             {body} exit 0"
        );
        AcpClientConfig::new("/bin/sh", workspace).args(["-c", script.as_str()])
    }

    #[test]
    fn a_projects_other_folders_are_reachable_and_a_read_only_one_is_never_written() {
        let root = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(root.path()).expect("canonical");
        let folder = |name: &str, read_only| crate::extra_dirs::ExtraDir {
            path: root.join(name),
            read_only,
        };
        let dirs = [folder("web", false), folder("designs", true)];
        for name in ["api", "web", "designs", "private"] {
            std::fs::create_dir_all(root.join(name)).expect("mkdir");
        }
        let allowed = |path: &str, write| {
            let path = root.join(path).display().to_string();
            allowed_path(&root.join("api"), &dirs, &path, write).is_ok()
        };
        assert!(allowed("api/a.rs", true));
        assert!(allowed("web/a.ts", true));
        assert!(allowed("designs/a.svg", false));
        assert!(!allowed("designs/a.svg", true));
        assert!(!allowed("private/key", false));
        assert!(!allowed("web/../private/key", false));
        // A relative path is the workspace's, never a way into another folder.
        assert!(allowed_path(&root.join("api"), &dirs, "../web/a.ts", false).is_err());
    }

    #[test]
    fn scoped_paths_reject_escapes_but_accept_relative_paths() {
        let workspace = tempfile::tempdir().expect("tempdir");
        let workspace = std::fs::canonicalize(workspace.path()).expect("canonical");
        assert_eq!(
            scoped_path(&workspace, "a/b.txt").expect("inside"),
            workspace.join("a/b.txt")
        );
        assert!(scoped_path(&workspace, "../outside").is_err());
        assert!(scoped_path(&workspace, "/etc/passwd").is_err());
    }

    #[cfg(unix)]
    #[test]
    fn scoped_paths_follow_links_only_inside_the_workspace() {
        use std::os::unix::fs::symlink;
        let root = tempfile::tempdir().expect("tempdir");
        let root = std::fs::canonicalize(root.path()).expect("canonical");
        let (workspace, outside) = (root.join("ws"), root.join("outside"));
        std::fs::create_dir_all(workspace.join("real")).expect("workspace");
        std::fs::create_dir_all(&outside).expect("outside");
        symlink(&outside, workspace.join("out")).expect("link");
        symlink(outside.join("missing"), workspace.join("dangling")).expect("link");
        symlink(workspace.join("real"), workspace.join("in")).expect("link");

        for escape in ["out/new/file", "out/file", "dangling", "dangling/file"] {
            assert!(
                matches!(
                    scoped_path(&workspace, escape),
                    Err(AcpError::OutsideWorkspace { .. })
                ),
                "{escape}"
            );
        }
        assert_eq!(
            scoped_path(&workspace, "in/new/file").expect("inside"),
            workspace.join("real/new/file")
        );
        assert_eq!(
            scoped_path(&workspace, "new/nested/file").expect("inside"),
            workspace.join("new/nested/file")
        );
    }
}
