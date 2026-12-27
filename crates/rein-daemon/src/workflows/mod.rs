//! Durable multi-stage workflows (ADR-152).
//!
//! A workflow is a TOML file in `<data dir>/workflows/` that chains `agent`,
//! `shell`, `ask`, `stop`, `workflow`, `sleep` and `signal` steps, each
//! optionally guarded by an `if`. The daemon watches the folder and reloads a file as soon as it changes; a file
//! that does not parse is listed with its error instead of being skipped
//! silently.
//!
//! # Durable runs
//!
//! A run executes the definition text it started with, stored on the run, so
//! an edit or a version bump never changes a run half way. Each step is
//! checkpointed in `workflows.db` when it starts (an agent's thread id is
//! chosen first, so it can be found again) and when it finishes, together
//! with the run's next position. After a restart:
//!
//! - a run between steps continues at the next one;
//! - a question keeps waiting;
//! - an agent step waits for its thread again (turns a stop cut short
//!   continue on their own, ADR-117);
//! - a shell step that was running is marked **Interrupted** and the run
//!   **Failed**: whether the command finished is unknown, so it is never run
//!   twice by itself. **Retry** runs it again;
//! - a sleep, a time limit and the pause before a step's next attempt are
//!   stored as the moment they end, so the time the daemon was down counts;
//! - a `workflow` step waits for the child run it already started.
//!
//! # Child runs
//!
//! A `workflow` step starts another workflow through that workflow's own
//! queue. The child is stored with the step that waits for it, so it starts
//! once. Cancelling a run cancels the runs below it in the same write. A
//! workflow can never run itself, directly or through others: files that do
//! are refused, and so is a child whose name is already among the runs above
//! it (an older definition may still be running).
//!
//! # Concurrency
//!
//! A workflow's `concurrency` caps its running and waiting runs; later runs
//! queue in start order, up to [`MAX_QUEUED_RUNS`]. Admission happens under
//! one lock, so two starts cannot both take the last slot.
//!
//! # Trust
//!
//! Commands come only from files in the data directory. A client starts a run
//! by name with a payload; a webhook, or an issue or pull request someone
//! opened (see `forge_events`), supplies a payload. Payload values reach
//! a shell step only as environment variables or standard input, never as
//! command text, and reach an agent prompt wrapped as untrusted data when a
//! webhook sent them.

mod agent;
mod agent_drive;
pub mod cli;
mod definition;
mod forge_events;
pub(crate) mod remote;
mod result;
mod settings;
mod shell;
mod store;
mod template;
#[cfg(test)]
mod tests;
mod withdraw;
mod work;

pub use agent::{AgentEnd, AgentHost, Launch, ManagerAgentHost};
pub use definition::{Definition, parse as parse_definition};
pub use forge_events::{
    EventError, EventSource, ForgeEventSource, IssueAttacher, ListedItem, ListedPage,
    OpenedBranches, OpenedItem, WatchedRepo,
};
pub use settings::WorkflowSettingsStore;
pub use store::{DB_FILE, RunFilter};

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rein_protocol::{
    ProtoError, ProtoErrorCode, ThreadId, WorkflowAsk, WorkflowChangeReason, WorkflowDefinition,
    WorkflowRunDetail, WorkflowRunId, WorkflowRunParent, WorkflowRunStatus, WorkflowRunSummary,
    WorkflowSettings, WorkflowSettingsView, WorkflowSignalField, WorkflowSignalFieldKind,
    WorkflowSignalWait, WorkflowStepKind, WorkflowStepRun, WorkflowStepStatus, WorkflowTrigger,
};
use serde_json::{Map, Value};
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast, watch};
use tokio::task::JoinHandle;

use crate::threads::Clock;

use definition::{Action, CallStep, ConditionOp, SleepStep, WaitLimit};
#[cfg(test)]
use store::TriggerRow;
use store::{
    AnswerError, CancelledRun, NewSignal, ParentRef, PendingStop, RunRow, ScheduleSlot,
    SignalError, SignalSpec, StepOutcome, StepRow, Store,
};
use template::{Context, Mode, StepValues};
use work::AgentWork;

/// The definitions folder inside the data directory.
pub const DIR: &str = "workflows";

/// Finished runs kept per workflow; older ones are deleted.
pub const KEEP_FINISHED_RUNS: u32 = 200;

/// Runs one workflow may have waiting for a slot.
pub const MAX_QUEUED_RUNS: u32 = 50;

/// The prefix of a workflow's public webhook path.
pub const WEBHOOK_PREFIX: &str = "/webhooks/workflows/";

/// Largest value one start-form field may carry.
pub const MAX_PAYLOAD_VALUE_BYTES: usize = 64 * 1024;

/// Largest signal payload, as JSON.
pub const MAX_SIGNAL_BYTES: usize = 64 * 1024;

/// Longest key a sender may give a start or a signal.
pub const MAX_SENDER_KEY_CHARS: usize = 128;

/// How deep `workflow` steps may nest, the first run included.
pub const MAX_NESTING: usize = 8;

/// Values one workflow may keep in its store.
pub const MAX_STORED_VALUES: u32 = 1000;

/// Largest stored value.
pub const MAX_STORED_VALUE_BYTES: usize = 64 * 1024;

/// How often a parent looks whether a cancelled child has really stopped.
const CHILD_STOP_CHECK: Duration = Duration::from_millis(250);

/// A scheduled slot later than this (the daemon was down, or workflows were
/// off) is skipped rather than run late.
const MISSED_SLOT_GRACE_MINUTES: i64 = 10;

/// How often the runner wakes with nothing scheduled.
const IDLE_WAKE: Duration = Duration::from_secs(60);

/// How long the runner lets a burst of file events settle before reloading.
const RELOAD_SETTLE: Duration = Duration::from_millis(200);

/// Pauses between attempts to save a checkpoint before the run is left for
/// the next start.
const CHECKPOINT_RETRIES: [Duration; 4] = [
    Duration::from_millis(20),
    Duration::from_millis(100),
    Duration::from_millis(500),
    Duration::from_secs(2),
];

/// How soon a scheduled start that could not be saved is tried again.
const SCHEDULE_RETRY: Duration = Duration::from_secs(30);

/// How long a stopped agent turn may take to end before the stop is sent
/// again and the run says why it is still stopping.
const STOP_PATIENCE: Duration = Duration::from_secs(10);

/// What a cancelled run says once its turn has ended.
const CANCELLED: &str = "Cancelled.";

/// Expands a leading `~` to the daemon user's home.
pub fn expand_home(path: &str) -> String {
    let trimmed = path.trim();
    let Some(home) = dirs::home_dir() else {
        return trimmed.to_owned();
    };
    if trimmed == "~" {
        home.display().to_string()
    } else if let Some(rest) = trimmed.strip_prefix("~/") {
        home.join(rest).display().to_string()
    } else {
        trimmed.to_owned()
    }
}

/// A change clients should re-read.
#[derive(Clone, Debug, PartialEq)]
pub struct WorkflowEvent {
    /// What happened.
    pub reason: WorkflowChangeReason,
    /// The workflow involved.
    pub workflow: Option<String>,
    /// The run involved.
    pub run_id: Option<WorkflowRunId>,
    /// A question that just opened.
    pub ask: Option<WorkflowAsk>,
}

/// Why a workflow request failed.
#[derive(Debug, PartialEq)]
pub enum WorkflowError {
    /// The Labs switch is off.
    Off,
    /// No such workflow or run.
    NotFound(String),
    /// The request cannot be carried out as written.
    Invalid(String),
    /// It conflicts with the current state.
    Conflict(String),
    /// Storage failed.
    Internal(String),
}

impl std::fmt::Display for WorkflowError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        match self {
            Self::Off => f.write_str("Workflows are off on this computer."),
            Self::NotFound(message)
            | Self::Invalid(message)
            | Self::Conflict(message)
            | Self::Internal(message) => f.write_str(message),
        }
    }
}

impl WorkflowError {
    /// The wire error.
    pub fn into_proto(self) -> ProtoError {
        match self {
            Self::Off => ProtoError::new(
                ProtoErrorCode::Unsupported,
                "Workflows are off on this computer",
                "Turn them on in Settings → Labs → Workflows.",
            ),
            Self::NotFound(message) => ProtoError::plain(ProtoErrorCode::NotFound, message),
            Self::Invalid(message) => ProtoError::plain(ProtoErrorCode::InvalidRequest, message),
            Self::Conflict(message) => ProtoError::plain(ProtoErrorCode::Conflict, message),
            Self::Internal(message) => ProtoError::plain(ProtoErrorCode::Internal, message),
        }
    }
}

impl From<store::StoreError> for WorkflowError {
    fn from(error: store::StoreError) -> Self {
        Self::Internal(error.to_string())
    }
}

type Result<T> = std::result::Result<T, WorkflowError>;

/// The first half of a webhook delivery.
#[derive(Debug, PartialEq)]
pub enum WebhookStart {
    /// The path names this workflow; read the body.
    Start(String),
    /// No enabled workflow owns the path.
    NotFound,
    /// Too many deliveries in the last minute.
    RateLimited,
}

/// One definition file as loaded.
#[derive(Clone, Debug, PartialEq)]
struct Loaded {
    file: String,
    source: String,
    result: std::result::Result<Arc<Definition>, String>,
}

/// One run's driver task and the handles that stop it.
struct Driver {
    generation: u64,
    /// The run's workflow: a driver holds a slot of it until it ends.
    workflow: String,
    cancel: watch::Sender<bool>,
    wake: Arc<Notify>,
    shell_cancel: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
}

/// How a run's driver ended.
enum DriveEnd {
    /// The run ended or is no longer active: its slot goes to the next run.
    Ended(String),
    /// Workflows were turned off, the daemon is stopping or the run went back
    /// to the queue: everything stays as stored.
    Held,
    /// Progress could not be saved even after retries. The run stays as
    /// stored and keeps its slot; it is not read back until the next start
    /// or until Workflows is turned back on, which resume it as a restart
    /// would.
    Stranded,
}

/// How a run is being started.
struct StartOptions<'a> {
    trigger: WorkflowTrigger,
    untrusted: bool,
    /// A scheduled start's next slot, saved with the run.
    slot: Option<ScheduleSlot>,
    /// A webhook delivery's path secret, checked again at admission.
    webhook_secret: Option<&'a str>,
    /// Tags on top of the definition's.
    tags: Vec<String>,
    /// In place of the definition's subject.
    subject: Option<String>,
    /// The sender's key for this start.
    key: Option<String>,
    /// The step that starts it.
    parent: Option<ParentRef>,
}

impl StartOptions<'_> {
    fn new(trigger: WorkflowTrigger) -> Self {
        Self {
            trigger,
            untrusted: false,
            slot: None,
            webhook_secret: None,
            tags: Vec::new(),
            subject: None,
            key: None,
            parent: None,
        }
    }
}

/// A start from the page, the CLI or an agent's tool.
#[derive(Clone, Debug, Default)]
pub struct StartRequest {
    /// The workflow's name.
    pub workflow: String,
    /// Form values by field name.
    pub values: BTreeMap<String, String>,
    /// Tags on top of the definition's.
    pub tags: Vec<String>,
    /// What the run is about, in place of the definition's subject.
    pub subject: Option<String>,
    /// The sender's key: repeating a start with it answers with the run it
    /// already started.
    pub idempotency_key: Option<String>,
    /// An agent asked for it, not the person.
    pub from_agent: bool,
    /// The values are not the person's own words, so agent prompts wrap them
    /// as data, as they do a webhook's.
    pub untrusted: bool,
}

/// A signal for a run.
#[derive(Clone, Debug)]
pub struct SignalRequest {
    /// The run.
    pub run_id: WorkflowRunId,
    /// The signal's name.
    pub name: String,
    /// Its fields.
    pub payload: Map<String, Value>,
    /// The sender's id: sending it again changes nothing.
    pub signal_id: Option<String>,
    /// The fields are not the person's own words. The run counts as untrusted
    /// from then on.
    pub untrusted: bool,
}

/// Whether a folder event can change what the definitions say. Reads and
/// opens (including the daemon's own rescans) and metadata-only changes do
/// not; writes, creates, removes and renames do.
fn reload_relevant(kind: &notify::EventKind) -> bool {
    use notify::EventKind;
    use notify::event::{AccessKind, AccessMode, ModifyKind};
    match kind {
        EventKind::Access(AccessKind::Close(AccessMode::Write)) => true,
        EventKind::Access(_) | EventKind::Modify(ModifyKind::Metadata(_)) => false,
        EventKind::Any
        | EventKind::Create(_)
        | EventKind::Modify(_)
        | EventKind::Remove(_)
        | EventKind::Other => true,
    }
}

/// The workflow engine.
#[derive(Clone)]
pub struct WorkflowService {
    inner: Arc<Inner>,
}

struct Inner {
    dir: PathBuf,
    store: Store,
    settings: WorkflowSettingsStore,
    agents: Arc<dyn AgentHost>,
    clock: Arc<dyn Clock>,
    defs: Mutex<BTreeMap<String, Loaded>>,
    drivers: Mutex<HashMap<WorkflowRunId, Driver>>,
    generations: std::sync::atomic::AtomicU64,
    admit: AsyncMutex<()>,
    events: broadcast::Sender<WorkflowEvent>,
    runner_wake: Notify,
    dirty: AtomicBool,
    closed: AtomicBool,
    /// How many times the folder was read.
    rescans: AtomicU64,
    runner: Mutex<Option<JoinHandle<()>>>,
    watcher: Mutex<Option<notify::RecommendedWatcher>>,
    deliveries: Mutex<HashMap<String, VecDeque<Instant>>>,
    /// Runs that start when an issue or pull request is opened.
    forge_events: forge_events::ForgeEvents,
}

fn lock<T>(mutex: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    mutex
        .lock()
        .unwrap_or_else(|poisoned| poisoned.into_inner())
}

impl WorkflowService {
    /// Opens the store and reads the definitions folder. Nothing runs until
    /// [`Self::start`].
    pub async fn open(
        data_dir: &Path,
        agents: Arc<dyn AgentHost>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self> {
        let store = Store::open(&data_dir.join(DB_FILE)).await?;
        Self::with_store(data_dir, store, agents, clock).await
    }

    async fn with_store(
        data_dir: &Path,
        store: Store,
        agents: Arc<dyn AgentHost>,
        clock: Arc<dyn Clock>,
    ) -> Result<Self> {
        let dir = data_dir.join(DIR);
        if let Err(error) = std::fs::create_dir_all(&dir) {
            tracing::warn!(%error, dir = %dir.display(), "could not create the workflows folder");
        }
        let (events, _) = broadcast::channel(256);
        let service = Self {
            inner: Arc::new(Inner {
                dir,
                store,
                settings: WorkflowSettingsStore::open(data_dir),
                agents,
                clock,
                defs: Mutex::default(),
                drivers: Mutex::default(),
                generations: std::sync::atomic::AtomicU64::new(0),
                admit: AsyncMutex::new(()),
                events,
                runner_wake: Notify::new(),
                dirty: AtomicBool::new(false),
                closed: AtomicBool::new(false),
                rescans: AtomicU64::new(0),
                runner: Mutex::default(),
                watcher: Mutex::default(),
                deliveries: Mutex::default(),
                forge_events: forge_events::ForgeEvents::default(),
            }),
        };
        service.reload().await;
        // Before anything can admit a run: a stop the last shutdown cut
        // short keeps its slot until the turn has ended.
        service.arm_pending_stops().await;
        Ok(service)
    }

    /// Starts the runner, the folder watcher and every run that was active.
    pub fn start(&self) {
        let weak = Arc::downgrade(&self.inner);
        let watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
            let Ok(event) = result else {
                return;
            };
            if !reload_relevant(&event.kind) {
                return;
            }
            if let Some(inner) = weak.upgrade() {
                inner.dirty.store(true, Ordering::Relaxed);
                inner.runner_wake.notify_one();
            }
        });
        match watcher {
            Ok(mut watcher) => {
                use notify::Watcher as _;
                if let Err(error) =
                    watcher.watch(&self.inner.dir, notify::RecursiveMode::NonRecursive)
                {
                    tracing::warn!(%error, "workflow files will reload when the page reads them");
                } else {
                    *lock(&self.inner.watcher) = Some(watcher);
                }
            }
            Err(error) => {
                tracing::warn!(%error, "workflow files will reload when the page reads them");
            }
        }
        let service = self.clone();
        *lock(&self.inner.runner) = Some(tokio::spawn(async move { service.runner().await }));
        self.start_forge_events();
        if self.enabled() {
            let service = self.clone();
            tokio::spawn(async move { service.resume_all().await });
        }
    }

    /// Stops every driver and the runner. Runs keep their state: the next
    /// start resumes them.
    pub async fn shutdown(&self) {
        self.inner.closed.store(true, Ordering::Relaxed);
        self.inner.runner_wake.notify_one();
        if let Some(runner) = lock(&self.inner.runner).take() {
            runner.abort();
        }
        self.inner.forge_events.stop();
        lock(&self.inner.watcher).take();
        let drivers: Vec<Driver> = lock(&self.inner.drivers).drain().map(|(_, d)| d).collect();
        for mut driver in drivers {
            // Abort first, so nothing is recorded; then end any command the
            // aborted step left running. A restart marks it interrupted.
            if let Some(task) = driver.task.take() {
                task.abort();
            }
            driver.shell_cancel.store(true, Ordering::SeqCst);
        }
        self.inner.store.close().await;
    }

    /// The change stream.
    pub fn subscribe(&self) -> broadcast::Receiver<WorkflowEvent> {
        self.inner.events.subscribe()
    }

    /// Whether the Labs switch is on.
    pub fn enabled(&self) -> bool {
        self.inner.settings.get().enabled
    }

    /// The definitions folder.
    pub fn dir(&self) -> &Path {
        &self.inner.dir
    }

    fn closed(&self) -> bool {
        self.inner.closed.load(Ordering::Relaxed)
    }

    fn now(&self) -> DateTime<Utc> {
        self.inner.clock.now()
    }

    fn emit(
        &self,
        reason: WorkflowChangeReason,
        workflow: Option<&str>,
        run_id: Option<&WorkflowRunId>,
        ask: Option<WorkflowAsk>,
    ) {
        let _ = self.inner.events.send(WorkflowEvent {
            reason,
            workflow: workflow.map(str::to_owned),
            run_id: run_id.cloned(),
            ask,
        });
    }

    fn require_on(&self) -> Result<()> {
        if self.enabled() {
            Ok(())
        } else {
            Err(WorkflowError::Off)
        }
    }

    // ------------------------------------------------------------------
    // Settings
    // ------------------------------------------------------------------

    /// The settings, as this connection may use them.
    pub fn settings_view(&self, editable: bool, can_run: bool) -> WorkflowSettingsView {
        WorkflowSettingsView {
            settings: self.inner.settings.get(),
            dir: self.inner.dir.display().to_string(),
            editable,
            can_run,
        }
    }

    /// Turns workflows on or off. On resumes every run that was held.
    pub async fn set_settings(&self, settings: WorkflowSettings) -> Result<()> {
        let was = self.enabled();
        self.inner
            .settings
            .set(settings.clone())
            .map_err(WorkflowError::Internal)?;
        if settings.enabled && !was {
            self.resume_all().await;
        }
        self.inner.runner_wake.notify_one();
        self.inner.forge_events.wake();
        self.emit(WorkflowChangeReason::Settings, None, None, None);
        Ok(())
    }

    // ------------------------------------------------------------------
    // Definitions
    // ------------------------------------------------------------------

    /// Re-reads the folder. Emits a change when any file differs, and lets
    /// queued runs into any slots a raised `concurrency` opened.
    async fn rescan(&self) {
        if self.reload().await {
            let names: Vec<String> = lock(&self.inner.defs).keys().cloned().collect();
            for name in names {
                self.pump(&name).await;
            }
        }
    }

    /// Re-reads the folder; true when anything changed.
    async fn reload(&self) -> bool {
        self.inner.rescans.fetch_add(1, Ordering::Relaxed);
        let dir = self.inner.dir.clone();
        let loaded = tokio::task::spawn_blocking(move || read_definitions(&dir))
            .await
            .unwrap_or_default();
        let changed = {
            let mut defs = lock(&self.inner.defs);
            let changed = *defs != loaded;
            *defs = loaded.clone();
            changed
        };
        for (name, entry) in &loaded {
            if let Ok(definition) = &entry.result
                && definition.trigger.webhook
                && let Err(error) = self.webhook_secret(name, false).await
            {
                tracing::warn!(%error, workflow = %name, "could not store the workflow's webhook path");
            }
        }
        if changed {
            self.emit(WorkflowChangeReason::Definitions, None, None, None);
            self.inner.runner_wake.notify_one();
            self.inner.forge_events.wake();
        }
        changed
    }

    fn definition(&self, name: &str) -> Option<(Arc<Definition>, String)> {
        lock(&self.inner.defs).get(name).and_then(|entry| {
            entry
                .result
                .as_ref()
                .ok()
                .map(|definition| (Arc::clone(definition), entry.source.clone()))
        })
    }

    fn concurrency_of(&self, name: &str) -> u32 {
        self.definition(name)
            .map(|(definition, _)| definition.concurrency)
            .unwrap_or(1)
    }

    /// Every definition file, re-read first so an edit shows at once.
    pub async fn list(&self) -> Result<Vec<WorkflowDefinition>> {
        self.rescan().await;
        let entries: Vec<(String, Loaded)> = lock(&self.inner.defs)
            .iter()
            .map(|(name, entry)| (name.clone(), entry.clone()))
            .collect();
        let mut out = Vec::with_capacity(entries.len());
        for (name, entry) in entries {
            let (active, queued) = self.inner.store.counts(&name).await?;
            match entry.result {
                Err(error) => out.push(WorkflowDefinition {
                    name: name.clone(),
                    file: entry.file,
                    error: Some(error),
                    version: 0,
                    title: name,
                    description: None,
                    steps: Vec::new(),
                    payload: Vec::new(),
                    schedule: None,
                    schedule_spec: None,
                    schedule_timezone: None,
                    next_run_at: None,
                    webhook: false,
                    events: None,
                    concurrency: 0,
                    active_runs: active,
                    queued_runs: queued,
                }),
                Ok(definition) => {
                    let (schedule, zone, next_run_at) = match &definition.trigger.schedule {
                        None => (None, None, None),
                        Some(spec) => {
                            let zone = definition
                                .trigger
                                .timezone
                                .clone()
                                .unwrap_or_else(|| crate::schedules::daemon_timezone().1);
                            let next = if self.enabled() {
                                self.inner.store.trigger(&name).await?.next_at
                            } else {
                                None
                            };
                            (
                                Some(format!("{} ({zone})", crate::schedules::describe(spec))),
                                Some(zone),
                                next,
                            )
                        }
                    };
                    out.push(WorkflowDefinition {
                        name,
                        file: entry.file,
                        error: None,
                        version: definition.version,
                        title: definition.title.clone(),
                        description: definition.description.clone(),
                        steps: definition
                            .steps
                            .iter()
                            .map(definition::Step::info)
                            .collect(),
                        payload: definition.payload.clone(),
                        schedule,
                        schedule_spec: definition.trigger.schedule.clone(),
                        schedule_timezone: zone,
                        next_run_at,
                        webhook: definition.trigger.webhook,
                        events: self.event_trigger_view(&definition),
                        concurrency: definition.concurrency,
                        active_runs: active,
                        queued_runs: queued,
                    });
                }
            }
        }
        Ok(out)
    }

    // ------------------------------------------------------------------
    // Reading runs
    // ------------------------------------------------------------------

    fn ask_of(run: &RunRow, step: &StepRow) -> Option<WorkflowAsk> {
        let open = step.status == Some(WorkflowStepStatus::Waiting)
            && step.kind == Some(WorkflowStepKind::Ask);
        open.then(|| WorkflowAsk {
            run_id: run.run_id.clone(),
            workflow: run.workflow.clone(),
            workflow_title: run.title.clone(),
            step_id: step.step_id.clone(),
            title: step.ask_title.clone().unwrap_or_default(),
            body: step.ask_body.clone(),
            choices: step.ask_choices.clone(),
            asked_at: step.started_at.unwrap_or(run.updated_at),
            expires_at: step.wake_at,
        })
    }

    fn signal_of(run: &RunRow, step: &StepRow) -> Option<WorkflowSignalWait> {
        let signal = step
            .signal
            .as_ref()
            .filter(|_| step.status == Some(WorkflowStepStatus::Waiting))?;
        Some(WorkflowSignalWait {
            step_id: step.step_id.clone(),
            name: signal.name.clone(),
            fields: signal.fields.clone(),
            waiting_since: step.started_at.unwrap_or(run.updated_at),
            expires_at: step.wake_at,
        })
    }

    async fn summary(&self, run: &RunRow) -> Result<WorkflowRunSummary> {
        let step = match run.status {
            WorkflowRunStatus::Succeeded | WorkflowRunStatus::Queued => None,
            _ => self.inner.store.step(&run.run_id, run.step_index).await?,
        };
        Ok(WorkflowRunSummary {
            run_id: run.run_id.clone(),
            workflow: run.workflow.clone(),
            title: run.title.clone(),
            version: run.version,
            trigger: run.trigger,
            status: run.status,
            current_step: step.as_ref().map(|step| step.step_id.clone()),
            detail: run.detail.clone(),
            ask: step.as_ref().and_then(|step| Self::ask_of(run, step)),
            created_at: run.created_at,
            updated_at: run.updated_at,
            finished_at: run.finished_at,
            subject: run.subject.clone(),
            tags: run.tags.clone(),
            parent: run.parent.as_ref().map(|parent| WorkflowRunParent {
                run_id: parent.run_id.clone(),
                step_id: parent.step_id.clone(),
            }),
            signal: step.as_ref().and_then(|step| Self::signal_of(run, step)),
            wake_at: step.as_ref().and_then(|step| step.wake_at),
        })
    }

    /// Recent runs of one workflow or all, newest first, plus every active run.
    pub async fn runs(
        &self,
        workflow: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<WorkflowRunSummary>> {
        let filter = RunFilter {
            workflow: workflow.map(str::to_owned),
            ..RunFilter::default()
        };
        self.find_runs(&filter, limit).await
    }

    /// Recent matching runs, newest first, plus every matching active run.
    pub async fn find_runs(
        &self,
        filter: &RunFilter,
        limit: Option<u32>,
    ) -> Result<Vec<WorkflowRunSummary>> {
        if filter.tags.len() > rein_protocol::WORKFLOW_TAGS_MAX {
            return Err(WorkflowError::Invalid(format!(
                "Look for at most {} tags at once.",
                rein_protocol::WORKFLOW_TAGS_MAX
            )));
        }
        let limit = limit
            .unwrap_or(50)
            .clamp(1, rein_protocol::WORKFLOW_RUNS_PAGE_MAX);
        let rows = self.inner.store.find_runs(filter, limit).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(self.summary(row).await?);
        }
        Ok(out)
    }

    async fn known_run(&self, run_id: &WorkflowRunId) -> Result<RunRow> {
        self.inner.store.run(run_id).await?.ok_or_else(|| {
            WorkflowError::NotFound(format!(
                "No workflow run `{run_id}` exists on this computer."
            ))
        })
    }

    /// One run with every step, including the ones not reached.
    pub async fn run(&self, run_id: &WorkflowRunId) -> Result<WorkflowRunDetail> {
        let run = self.known_run(run_id).await?;
        let rows = self.inner.store.steps(run_id).await?;
        let definition = definition::parse(&run.workflow, &run.definition).ok();
        let mut steps = Vec::new();
        if let Some(definition) = &definition {
            for (index, step) in definition.steps.iter().enumerate() {
                let row = rows.iter().find(|row| row.step_index == index);
                steps.push(WorkflowStepRun {
                    id: step.id.clone(),
                    kind: step.kind(),
                    summary: step.summary(),
                    status: row
                        .and_then(|row| row.status)
                        .unwrap_or(WorkflowStepStatus::Pending),
                    output: row.and_then(|row| row.output.clone()),
                    exit_code: row.and_then(|row| row.exit_code),
                    thread_id: row.and_then(StepRow::local_thread).map(ThreadId::new),
                    error: row.and_then(|row| row.error.clone()),
                    started_at: row.and_then(|row| row.started_at),
                    finished_at: row.and_then(|row| row.finished_at),
                    attempt: row.map(|row| row.attempt).filter(|attempt| *attempt > 0),
                    attempts: step.retry.as_ref().map(|retry| retry.attempts),
                    wake_at: row.and_then(|row| row.wake_at),
                    child_run_id: row.and_then(|row| row.child_run_id.clone()),
                });
            }
        }
        Ok(WorkflowRunDetail {
            summary: self.summary(&run).await?,
            payload: serde_json::from_str::<Value>(&run.payload)
                .and_then(|value| serde_json::to_string_pretty(&value))
                .unwrap_or(run.payload),
            steps,
        })
    }

    /// Every open question, oldest first.
    pub async fn asks(&self) -> Result<Vec<WorkflowAsk>> {
        let mut asks = Vec::new();
        for run in self.inner.store.active_runs().await? {
            if run.status != WorkflowRunStatus::Waiting {
                continue;
            }
            if let Some(step) = self.inner.store.step(&run.run_id, run.step_index).await?
                && let Some(ask) = Self::ask_of(&run, &step)
            {
                asks.push(ask);
            }
        }
        asks.sort_by_key(|ask| ask.asked_at);
        Ok(asks)
    }

    // ------------------------------------------------------------------
    // Starting, answering, cancelling, retrying
    // ------------------------------------------------------------------

    /// Starts a run by hand with only its form's values.
    pub async fn start_run(
        &self,
        workflow: &str,
        values: BTreeMap<String, String>,
    ) -> Result<WorkflowRunSummary> {
        self.start_with(StartRequest {
            workflow: workflow.to_owned(),
            values,
            ..StartRequest::default()
        })
        .await
    }

    /// Starts a run from the start form, the CLI or an agent's tool.
    pub async fn start_with(&self, request: StartRequest) -> Result<WorkflowRunSummary> {
        self.require_on()?;
        self.rescan().await;
        let (definition, source) = self.usable(&request.workflow)?;
        let payload = Self::form_payload(&definition, &request.values)?;
        let tags = definition::check_tags(request.tags)
            .map_err(|error| WorkflowError::Invalid(format!("Tags: {error}")))?;
        let subject = match request.subject.as_deref().map(str::trim) {
            None | Some("") => None,
            Some(subject)
                if subject.chars().count() > rein_protocol::WORKFLOW_SUBJECT_MAX_CHARS
                    || subject.chars().any(char::is_control) =>
            {
                return Err(WorkflowError::Invalid(format!(
                    "A subject is one line of at most {} characters.",
                    rein_protocol::WORKFLOW_SUBJECT_MAX_CHARS
                )));
            }
            Some(subject) => Some(subject.to_owned()),
        };
        let trigger = if request.from_agent {
            WorkflowTrigger::Agent
        } else {
            WorkflowTrigger::Manual
        };
        self.create_run(
            &definition,
            source,
            Value::Object(payload),
            StartOptions {
                untrusted: request.untrusted,
                tags,
                subject,
                key: sender_key("idempotency key", request.idempotency_key)?,
                ..StartOptions::new(trigger)
            },
        )
        .await
    }

    /// Checks start-form values against the form and fills in its defaults.
    fn form_payload(
        definition: &Definition,
        values: &BTreeMap<String, String>,
    ) -> Result<Map<String, Value>> {
        let mut payload = Map::new();
        for key in values.keys() {
            if !definition.payload.iter().any(|field| &field.name == key) {
                return Err(WorkflowError::Invalid(format!(
                    "`{key}` is not a payload field of {}.",
                    definition.title
                )));
            }
        }
        for field in &definition.payload {
            let value = values
                .get(&field.name)
                .cloned()
                .filter(|value| !value.is_empty())
                .or_else(|| field.default.clone());
            match value {
                Some(value) if value.len() > MAX_PAYLOAD_VALUE_BYTES => {
                    return Err(WorkflowError::Invalid(format!(
                        "{} is larger than {} KiB.",
                        field.label,
                        MAX_PAYLOAD_VALUE_BYTES / 1024
                    )));
                }
                Some(value) => {
                    payload.insert(field.name.clone(), Value::String(value));
                }
                None if field.required => {
                    return Err(WorkflowError::Invalid(format!(
                        "{} is required.",
                        field.label
                    )));
                }
                None => {}
            }
        }
        Ok(payload)
    }

    fn usable(&self, workflow: &str) -> Result<(Arc<Definition>, String)> {
        match lock(&self.inner.defs).get(workflow) {
            None => Err(WorkflowError::NotFound(format!(
                "No workflow named `{workflow}` is in the workflows folder."
            ))),
            Some(Loaded {
                result: Err(error), ..
            }) => Err(WorkflowError::Invalid(format!(
                "{workflow}.toml cannot run until it is fixed: {error}"
            ))),
            Some(Loaded {
                result: Ok(definition),
                source,
                ..
            }) => Ok((Arc::clone(definition), source.clone())),
        }
    }

    fn defaults(definition: &Definition) -> Map<String, Value> {
        definition
            .payload
            .iter()
            .filter_map(|field| {
                field
                    .default
                    .clone()
                    .map(|value| (field.name.clone(), Value::String(value)))
            })
            .collect()
    }

    /// A queued run of `definition`, with its tags and subject settled.
    fn new_run(
        &self,
        definition: &Definition,
        source: String,
        payload: Value,
        start: &StartOptions<'_>,
    ) -> RunRow {
        let now = self.now();
        let run_id = WorkflowRunId::generate();
        let subject = start.subject.clone().or_else(|| {
            let context = Context {
                payload: payload.clone(),
                run_id: run_id.0.clone(),
                workflow: definition.name.clone(),
                ..Context::default()
            };
            let rendered = context.render(definition.subject.as_deref()?, Mode::Plain);
            definition::tidy_subject(&rendered.ok()?)
        });
        let mut tags = definition.tags.clone();
        for tag in &start.tags {
            if !tags.contains(tag) {
                tags.push(tag.clone());
            }
        }
        RunRow {
            run_id,
            workflow: definition.name.clone(),
            version: definition.version,
            title: definition.title.clone(),
            definition: source,
            trigger: start.trigger,
            payload: payload.to_string(),
            untrusted: start.untrusted,
            status: WorkflowRunStatus::Queued,
            step_index: 0,
            detail: None,
            created_at: now,
            updated_at: now,
            finished_at: None,
            subject,
            tags,
            parent: start.parent.clone(),
            idempotency_key: start.key.clone(),
        }
    }

    /// Why the workflow's queue takes no more runs, when it does not. The
    /// admission lock is held.
    async fn queue_full(&self, definition: &Definition) -> Result<Option<String>> {
        let (_, queued) = self.slots(&definition.name).await?;
        let free = definition
            .concurrency
            .saturating_sub(self.active_count(&definition.name).await?);
        Ok((queued >= free.saturating_add(MAX_QUEUED_RUNS)).then(|| {
            format!(
                "{queued} runs of {} are already waiting for a free slot. Try again when one finishes.",
                definition.title
            )
        }))
    }

    /// Admits a new run through the one queue every start goes through.
    ///
    /// The run is stored as queued and the queue is pumped under the same
    /// admission lock, so a new start never jumps runs already waiting, and
    /// a scheduled start saves its schedule's next slot in the same write.
    async fn create_run(
        &self,
        definition: &Definition,
        source: String,
        payload: Value,
        start: StartOptions<'_>,
    ) -> Result<WorkflowRunSummary> {
        self.require_on()?;
        let mut run = self.new_run(definition, source, payload, &start);
        let refused = {
            let _admission = self.inner.admit.lock().await;
            if let Some(secret) = start.webhook_secret {
                // The delivery was checked before its body was read; the
                // workflow may have changed since. Admit it only if the
                // definition being run still takes webhooks and the path is
                // still this workflow's.
                let stored = self.inner.store.trigger(&definition.name).await?;
                let current = stored
                    .webhook_secret
                    .as_deref()
                    .is_some_and(|stored| crate::schedules::constant_time_eq(stored, secret));
                if !definition.trigger.webhook || !current {
                    return Err(WorkflowError::NotFound(
                        "No workflow owns this webhook path.".into(),
                    ));
                }
            }
            if let Some(key) = &run.idempotency_key
                && let Some(known) = self.inner.store.run_by_key(&run.workflow, key).await?
            {
                // The same start again: its run, whatever became of it.
                if same_json(&known.payload, &run.payload) {
                    return self.summary(&known).await;
                }
                return Err(WorkflowError::Conflict(format!(
                    "The idempotency key `{key}` already started {} with other values.",
                    known.run_id
                )));
            }
            let refused = self.queue_full(definition).await?;
            let slot = start
                .slot
                .as_ref()
                .map(|slot| (definition.name.as_str(), slot));
            match &refused {
                // A scheduled slot that cannot start is recorded as a failed
                // run, with the slot moved on in the same write, so it shows
                // in the history instead of disappearing. Retry starts it.
                Some(reason) if slot.is_some() => {
                    run.status = WorkflowRunStatus::Failed;
                    run.detail = Some(format!("This scheduled run did not start: {reason}"));
                    run.finished_at = Some(run.created_at);
                    self.inner.store.insert_run_with_slot(&run, slot).await?;
                    // A schedule blocked for a night must not pile up rows
                    // past the history's limit.
                    if let Err(error) = self
                        .inner
                        .store
                        .prune(&definition.name, KEEP_FINISHED_RUNS)
                        .await
                    {
                        tracing::warn!(%error, "could not prune old workflow runs");
                    }
                }
                Some(reason) => return Err(WorkflowError::Conflict(reason.clone())),
                None => {
                    self.inner.store.insert_run_with_slot(&run, slot).await?;
                    self.pump_locked(&definition.name).await;
                }
            }
            refused
        };
        self.emit(
            WorkflowChangeReason::Run,
            Some(&run.workflow),
            Some(&run.run_id),
            None,
        );
        if let Some(reason) = refused {
            return Err(WorkflowError::Conflict(reason));
        }
        let stored = self.inner.store.run(&run.run_id).await?.unwrap_or(run);
        self.summary(&stored).await
    }

    /// Answers a run's question and lets it continue.
    pub async fn answer(&self, run_id: &WorkflowRunId, step_id: &str, choice: &str) -> Result<()> {
        self.require_on()?;
        match self
            .inner
            .store
            .answer(run_id, step_id, choice, self.now())
            .await
        {
            Ok(_) => {}
            Err(AnswerError::NotWaiting) => {
                return Err(WorkflowError::Conflict(
                    "This question was already answered or its run ended.".into(),
                ));
            }
            Err(AnswerError::BadChoice(choices)) => {
                return Err(WorkflowError::Invalid(format!(
                    "Answer with one of: {}.",
                    choices.join(", ")
                )));
            }
            Err(AnswerError::Store(error)) => return Err(WorkflowError::Internal(error)),
        }
        self.move_on(run_id).await
    }

    /// Lets a run whose wait just ended continue.
    async fn move_on(&self, run_id: &WorkflowRunId) -> Result<()> {
        let run = self.inner.store.run(run_id).await?;
        // Only an admitted run may get a driver here: one for a queued run
        // would be in the way of the driver its admission starts.
        if !self.wake(run_id)
            && let Some(run) = &run
            && matches!(
                run.status,
                WorkflowRunStatus::Running | WorkflowRunStatus::Waiting
            )
        {
            self.spawn_driver(run_id.clone(), run.workflow.clone());
        }
        self.emit(
            WorkflowChangeReason::Run,
            run.as_ref().map(|run| run.workflow.as_str()),
            Some(run_id),
            None,
        );
        Ok(())
    }

    /// Makes a run's driver read its run again. False when it has none.
    fn wake(&self, run_id: &WorkflowRunId) -> bool {
        let wake = lock(&self.inner.drivers)
            .get(run_id)
            .map(|driver| Arc::clone(&driver.wake));
        match wake {
            Some(wake) => {
                wake.notify_one();
                true
            }
            None => false,
        }
    }

    /// Sends a run a signal. The payload is checked against the fields the
    /// run's own definition gives. A signal that comes before its step is
    /// reached, or while the run is queued, is kept for it.
    pub async fn signal(&self, request: SignalRequest) -> Result<()> {
        self.require_on()?;
        let SignalRequest {
            run_id,
            name,
            payload,
            signal_id,
            untrusted,
        } = request;
        let run = self.known_run(&run_id).await?;
        let definition = definition::parse(&run.workflow, &run.definition).map_err(|error| {
            WorkflowError::Conflict(format!(
                "The definition this run started with cannot be read: {error}"
            ))
        })?;
        let mut steps = Vec::new();
        let mut fields: &[WorkflowSignalField] = &[];
        for (index, step) in definition.steps.iter().enumerate() {
            if let Action::Signal(signal) = &step.action
                && signal.name == name
            {
                steps.push(index);
                fields = &signal.fields;
            }
        }
        if steps.is_empty() {
            return Err(WorkflowError::Invalid(format!(
                "{} waits for no signal called `{name}`.",
                run.title
            )));
        }
        check_signal(fields, &payload).map_err(WorkflowError::Invalid)?;
        let payload = Value::Object(payload).to_string();
        if payload.len() > MAX_SIGNAL_BYTES {
            return Err(WorkflowError::Invalid(format!(
                "The signal is larger than {} KiB.",
                MAX_SIGNAL_BYTES / 1024
            )));
        }
        let signal = NewSignal {
            signal_id: sender_key("signal id", signal_id)?
                .unwrap_or_else(|| uuid::Uuid::now_v7().to_string()),
            name,
            payload,
            untrusted,
        };
        match self
            .inner
            .store
            .signal(&run_id, &signal, &steps, self.now())
            .await
        {
            Ok(()) => self.move_on(&run_id).await,
            Err(SignalError::NotWaiting) => Err(WorkflowError::Conflict(format!(
                "This run has ended or is past every step that waits for `{}`.",
                signal.name
            ))),
            Err(SignalError::AlreadySent) => Err(WorkflowError::Conflict(format!(
                "`{}` was already sent and this run has not read it yet.",
                signal.name
            ))),
            Err(SignalError::IdReused) => Err(WorkflowError::Conflict(format!(
                "The signal id `{}` was already used for another signal.",
                signal.signal_id
            ))),
            Err(SignalError::Store(error)) => Err(WorkflowError::Internal(error)),
        }
    }

    /// Cancels a run and the runs it started, ending their commands or
    /// stopping their agent turns.
    ///
    /// The runs are cancelled at once, but each slot stays taken until its
    /// driver has ended the command or the turn: the next run never starts
    /// beside a command that is still writing.
    pub async fn cancel(&self, run_id: &WorkflowRunId) -> Result<()> {
        let run = self.known_run(run_id).await?;
        let cancelled = self.inner.store.cancel(run_id, self.now()).await?;
        if cancelled.is_empty() {
            return Err(WorkflowError::Conflict(
                "This run has already ended.".into(),
            ));
        }
        let mut workflows = BTreeSet::new();
        for ended in cancelled {
            self.halt_cancelled(&ended).await;
            self.emit(
                WorkflowChangeReason::Run,
                Some(&ended.workflow),
                Some(&ended.run_id),
                None,
            );
            workflows.insert(ended.workflow);
        }
        if let Some(parent) = &run.parent {
            self.wake(&parent.run_id);
        }
        for workflow in workflows {
            self.prune_and_pump(&workflow).await;
        }
        Ok(())
    }

    /// Ends what a run cancelled in the store is still doing.
    async fn halt_cancelled(&self, run: &CancelledRun) {
        let driver = lock(&self.inner.drivers).get(&run.run_id).map(|driver| {
            (
                driver.cancel.clone(),
                Arc::clone(&driver.wake),
                Arc::clone(&driver.shell_cancel),
            )
        });
        if let Some((cancel, wake, shell_cancel)) = driver {
            shell_cancel.store(true, Ordering::SeqCst);
            let _ = cancel.send(true);
            wake.notify_one();
            return;
        }
        // A held run (workflows off) has no driver; its agent turn may still
        // be going.
        let step = match self.inner.store.step(&run.run_id, run.step_index).await {
            Ok(step) => step,
            Err(error) => {
                tracing::warn!(%error, run = %run.run_id, "could not read a cancelled workflow run's step");
                return;
            }
        };
        if let Some(step) = step
            && step.kind == Some(WorkflowStepKind::Agent)
            && let Some(work) = AgentWork::of(&step)
            && let Err(error) = self.inner.agents.stop(&work).await
        {
            tracing::warn!(%error, run = %run.run_id, "could not stop a held workflow run's agent turn");
        }
    }

    /// Runs a failed run's failed step again, through the same queue as a
    /// new start and within the same cap.
    pub async fn retry(&self, run_id: &WorkflowRunId) -> Result<()> {
        self.require_on()?;
        let run = self.known_run(run_id).await?;
        {
            let _admission = self.inner.admit.lock().await;
            if run.status == WorkflowRunStatus::Failed {
                let (_, queued) = self.slots(&run.workflow).await?;
                let free = self
                    .concurrency_of(&run.workflow)
                    .saturating_sub(self.active_count(&run.workflow).await?);
                if queued >= free.saturating_add(MAX_QUEUED_RUNS) {
                    // Refused before the failed step's checkpoint is dropped,
                    // so the run stays exactly as it was.
                    return Err(WorkflowError::Conflict(format!(
                        "{queued} runs of {} are already waiting for a free slot. Retry when one finishes.",
                        run.title
                    )));
                }
            }
            if !self.inner.store.retry(run_id, self.now()).await? {
                return Err(WorkflowError::Conflict(
                    "Only a failed run can be retried.".into(),
                ));
            }
            self.pump_locked(&run.workflow).await;
        }
        self.emit(
            WorkflowChangeReason::Run,
            Some(&run.workflow),
            Some(run_id),
            None,
        );
        Ok(())
    }

    // ------------------------------------------------------------------
    // A workflow's stored values
    // ------------------------------------------------------------------

    /// One value a workflow keeps between runs.
    pub async fn stored_value(&self, workflow: &str, key: &str) -> Result<Option<String>> {
        self.known_workflow(workflow)?;
        Ok(self.inner.store.value(workflow, key).await?)
    }

    /// A workflow's stored values whose keys start with `prefix`, by key.
    pub async fn stored_values(
        &self,
        workflow: &str,
        prefix: &str,
    ) -> Result<Vec<(String, String)>> {
        self.known_workflow(workflow)?;
        Ok(self.inner.store.values(workflow, prefix).await?)
    }

    /// Stores a value under a key, replacing the one it had.
    pub async fn store_value(&self, workflow: &str, key: &str, value: &str) -> Result<()> {
        self.require_on()?;
        self.known_workflow(workflow)?;
        let valid = (1..=MAX_SENDER_KEY_CHARS).contains(&key.len())
            && key
                .chars()
                .all(|c| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | '.' | '/' | ':'));
        if !valid {
            return Err(WorkflowError::Invalid(format!(
                "A key is 1 to {MAX_SENDER_KEY_CHARS} letters, digits or - _ . / :."
            )));
        }
        if value.len() > MAX_STORED_VALUE_BYTES {
            return Err(WorkflowError::Invalid(format!(
                "The value is larger than {} KiB.",
                MAX_STORED_VALUE_BYTES / 1024
            )));
        }
        let stored = self
            .inner
            .store
            .set_value(workflow, key, value, MAX_STORED_VALUES, self.now())
            .await?;
        if !stored {
            return Err(WorkflowError::Conflict(format!(
                "{workflow} already keeps {MAX_STORED_VALUES} values. Delete one first."
            )));
        }
        Ok(())
    }

    /// Deletes a stored value. False when there was none.
    pub async fn delete_stored_value(&self, workflow: &str, key: &str) -> Result<bool> {
        self.require_on()?;
        self.known_workflow(workflow)?;
        Ok(self.inner.store.delete_value(workflow, key).await?)
    }

    /// Whether the folder has this workflow, usable or not.
    fn known_workflow(&self, workflow: &str) -> Result<()> {
        if lock(&self.inner.defs).contains_key(workflow) {
            Ok(())
        } else {
            Err(WorkflowError::NotFound(format!(
                "No workflow named `{workflow}` is in the workflows folder."
            )))
        }
    }

    // ------------------------------------------------------------------
    // Drivers and admission
    // ------------------------------------------------------------------

    /// Finishes every stop a restart, or Workflows being off, left pending,
    /// each holding its workflow's slot until the turn has ended.
    async fn arm_pending_stops(&self) {
        match self.inner.store.pending_stops().await {
            Ok(stops) => {
                for stop in stops {
                    self.spawn_stopper(stop);
                }
            }
            Err(error) => {
                tracing::warn!(%error, "could not read the workflow turns still being stopped");
            }
        }
    }

    /// Keeps the turns of cancelled runs from being continued after a
    /// restart (ADR-117). The daemon calls this before it continues the
    /// turns the restart cut short: the run was cancelled, so its turn is
    /// over even though the restart interrupted its stop. Any auto-resume
    /// the turn armed is cancelled too.
    pub async fn hold_cancelled_turns(&self) {
        let stops = match self.inner.store.pending_stops().await {
            Ok(stops) => stops,
            Err(error) => {
                tracing::warn!(%error, "could not read the workflow turns still being stopped");
                return;
            }
        };
        for stop in stops {
            let work = AgentWork::read(&stop.thread_id, stop.work.as_deref());
            // Another computer continues nothing of ours, and must not hold
            // up the start of this one.
            if work.computer.is_some() || !self.inner.agents.exists(&work).await {
                continue;
            }
            if let Err(error) = self.inner.agents.forget_restart(&work).await {
                tracing::warn!(%error, run = %stop.run_id, "a cancelled workflow turn may be continued after the restart");
            }
            if let Err(error) = self.inner.agents.stop(&work).await {
                tracing::warn!(%error, run = %stop.run_id, "a cancelled workflow turn could not be stopped");
            }
        }
    }

    /// Starts the thread manager's ticker once the turns of cancelled runs
    /// are held. The ticker fires due auto-resumes, and a cancelled step's
    /// turn that ignored its stop can leave one armed across a restart; the
    /// hold cancels it first, so the first tick cannot deliver that work.
    pub async fn start_ticker_after_held_turns(&self, manager: &crate::threads::ThreadManager) {
        self.hold_cancelled_turns().await;
        manager.start_ticker();
    }

    /// Finishes stopping a cancelled run's agent turn whose driver is gone.
    /// Like a driver, it holds the workflow's slot until the turn has ended,
    /// then forgets the stop and admits the next run.
    fn spawn_stopper(&self, stop: PendingStop) {
        if self.closed() {
            return;
        }
        let mut drivers = lock(&self.inner.drivers);
        if drivers.contains_key(&stop.run_id) {
            return;
        }
        // Held before the task runs, so a daemon that opens Workflows before
        // its ticker never fires the cancelled turn's resume (ADR-152).
        let work = AgentWork::read(&stop.thread_id, stop.work.as_deref());
        self.inner.agents.hold_resumes(&work);
        let generation = self.inner.generations.fetch_add(1, Ordering::Relaxed);
        let (cancel, cancel_rx) = watch::channel(false);
        let service = self.clone();
        let task = {
            let stop = stop.clone();
            tokio::spawn(async move {
                let agents = &service.inner.agents;
                let settled = if agents.exists(&work).await {
                    // Forgotten before the stop is cleared, so the daemon's
                    // continuation never finds the mark once the slot is free.
                    if let Err(error) = agents.forget_restart(&work).await {
                        tracing::warn!(%error, run = %stop.run_id, "a cancelled workflow turn may be continued after the restart");
                    }
                    service
                        .halt_agent(&stop.run_id, &stop.workflow, &work, &cancel_rx, None)
                        .await
                } else {
                    true
                };
                // Forgotten while the slot is still held, so a second read
                // of the pending stops cannot arm it again. A daemon that is
                // stopping keeps it saved.
                if settled && let Err(error) = service.inner.store.clear_stop(&stop.run_id).await {
                    tracing::warn!(%error, run = %stop.run_id, "could not forget a finished workflow stop");
                }
                if settled {
                    agents.release_resumes(&work);
                }
                {
                    let mut drivers = lock(&service.inner.drivers);
                    if drivers
                        .get(&stop.run_id)
                        .is_some_and(|driver| driver.generation == generation)
                    {
                        drivers.remove(&stop.run_id);
                    }
                }
                if settled {
                    service.prune_and_pump(&stop.workflow).await;
                }
            })
        };
        drivers.insert(
            stop.run_id,
            Driver {
                generation,
                workflow: stop.workflow,
                cancel,
                wake: Arc::new(Notify::new()),
                shell_cancel: Arc::new(AtomicBool::new(false)),
                task: Some(task),
            },
        );
    }

    /// Starts every held or interrupted run's driver and fills free slots.
    async fn resume_all(&self) {
        {
            // Under the admission lock, so no run is admitted beside a turn
            // that is still being stopped.
            let _admission = self.inner.admit.lock().await;
            self.arm_pending_stops().await;
        }
        let runs = match self.inner.store.active_runs().await {
            Ok(runs) => runs,
            Err(error) => {
                tracing::warn!(%error, "could not read active workflow runs");
                return;
            }
        };
        let mut workflows = HashSet::new();
        for run in runs {
            match run.status {
                WorkflowRunStatus::Running | WorkflowRunStatus::Waiting => {
                    self.spawn_driver(run.run_id, run.workflow.clone());
                }
                _ => {}
            }
            workflows.insert(run.workflow);
        }
        for workflow in workflows {
            self.pump(&workflow).await;
        }
    }

    /// Queued runs, from the store.
    async fn slots(&self, workflow: &str) -> Result<(u32, u32)> {
        Ok(self.inner.store.counts(workflow).await?)
    }

    /// Runs holding a slot: every running or waiting run, plus every run whose
    /// driver has not finished stopping (a cancelled command that is still
    /// being ended).
    async fn active_count(&self, workflow: &str) -> Result<u32> {
        let mut holding: HashSet<WorkflowRunId> = self
            .inner
            .store
            .active_ids(workflow)
            .await?
            .into_iter()
            .collect();
        holding.extend(
            lock(&self.inner.drivers)
                .iter()
                .filter(|(_, driver)| driver.workflow == workflow)
                .map(|(run_id, _)| run_id.clone()),
        );
        Ok(u32::try_from(holding.len()).unwrap_or(u32::MAX))
    }

    fn spawn_driver(&self, run_id: WorkflowRunId, workflow: String) {
        if self.closed() {
            return;
        }
        let mut drivers = lock(&self.inner.drivers);
        if drivers.contains_key(&run_id) {
            return;
        }
        let generation = self.inner.generations.fetch_add(1, Ordering::Relaxed);
        let (cancel, cancel_rx) = watch::channel(false);
        let wake = Arc::new(Notify::new());
        let shell_cancel = Arc::new(AtomicBool::new(false));
        let service = self.clone();
        let task = {
            let run_id = run_id.clone();
            let wake = Arc::clone(&wake);
            let shell_cancel = Arc::clone(&shell_cancel);
            tokio::spawn(async move {
                let end = service.drive(&run_id, cancel_rx, wake, shell_cancel).await;
                // A cancelled step's turn has ended by now. Forgotten while
                // the slot is still held, so nothing arms it again.
                if matches!(end, DriveEnd::Ended(_))
                    && let Err(error) = service.inner.store.clear_stop(&run_id).await
                {
                    tracing::warn!(%error, run = %run_id, "could not forget a finished workflow stop");
                }
                {
                    let mut drivers = lock(&service.inner.drivers);
                    if drivers
                        .get(&run_id)
                        .is_some_and(|driver| driver.generation == generation)
                    {
                        drivers.remove(&run_id);
                    }
                }
                let workflow = match end {
                    DriveEnd::Ended(workflow) => workflow,
                    DriveEnd::Held => return,
                    DriveEnd::Stranded => {
                        // Nothing is respawned: a new driver would read the
                        // stale checkpoint as an interruption. The run keeps
                        // its slot until the next start or until Workflows
                        // is turned back on.
                        tracing::warn!(run = %run_id, "a workflow run is left for the next start because its progress could not be saved");
                        return;
                    }
                };
                // Its slot is free, so a parent waiting for it can go on.
                if let Ok(Some(run)) = service.inner.store.run(&run_id).await
                    && let Some(parent) = &run.parent
                {
                    service.wake(&parent.run_id);
                }
                service.prune_and_pump(&workflow).await;
                // A retry that landed while this driver was on its way out
                // found it still registered and started nothing; pick the run
                // up again.
                if service.enabled()
                    && !service.closed()
                    && let Ok(Some(run)) = service.inner.store.run(&run_id).await
                    && matches!(
                        run.status,
                        WorkflowRunStatus::Running | WorkflowRunStatus::Waiting
                    )
                {
                    service.spawn_driver(run_id, workflow);
                }
            })
        };
        drivers.insert(
            run_id,
            Driver {
                generation,
                workflow,
                cancel,
                wake,
                shell_cancel,
                task: Some(task),
            },
        );
    }

    async fn prune_and_pump(&self, workflow: &str) {
        if let Err(error) = self.inner.store.prune(workflow, KEEP_FINISHED_RUNS).await {
            tracing::warn!(%error, "could not prune old workflow runs");
        }
        self.pump(workflow).await;
    }

    /// Admits queued runs, oldest first, while the workflow has free slots.
    async fn pump(&self, workflow: &str) {
        let _admission = self.inner.admit.lock().await;
        self.pump_locked(workflow).await;
    }

    /// [`Self::pump`] with the admission lock already held.
    async fn pump_locked(&self, workflow: &str) {
        if !self.enabled() || self.closed() {
            return;
        }
        let limit = self.concurrency_of(workflow);
        loop {
            let Ok(active) = self.active_count(workflow).await else {
                return;
            };
            if active >= limit {
                return;
            }
            let Ok(Some(next)) = self.inner.store.oldest_queued(workflow).await else {
                return;
            };
            match self.inner.store.admit(&next.run_id, self.now()).await {
                Ok(true) => {
                    self.spawn_driver(next.run_id.clone(), workflow.to_owned());
                    self.emit(
                        WorkflowChangeReason::Run,
                        Some(workflow),
                        Some(&next.run_id),
                        None,
                    );
                }
                Ok(false) => {}
                Err(error) => {
                    tracing::warn!(%error, "could not admit a queued workflow run");
                    return;
                }
            }
        }
    }

    fn context(run: &RunRow, rows: &[StepRow]) -> Context {
        let mut steps = HashMap::new();
        for row in rows {
            let Some(status) = row.status else { continue };
            if matches!(
                status,
                WorkflowStepStatus::Succeeded
                    | WorkflowStepStatus::Skipped
                    | WorkflowStepStatus::Failed
            ) {
                steps.insert(
                    row.step_id.clone(),
                    StepValues {
                        output: row.output.clone(),
                        exit_code: row.exit_code,
                        choice: row.choice.clone(),
                        thread: row.local_thread(),
                        status: status.as_str().to_owned(),
                        error: row.error.clone(),
                    },
                );
            }
        }
        Context {
            payload: serde_json::from_str(&run.payload).unwrap_or(Value::Null),
            untrusted: run.untrusted,
            steps,
            run_id: run.run_id.0.clone(),
            workflow: run.workflow.clone(),
        }
    }

    /// Writes a checkpoint, trying again a few times before giving up. A
    /// write that still fails leaves the run as stored; it never means the
    /// run ended.
    async fn durably<T, F, Fut>(&self, what: &str, mut write: F) -> Option<T>
    where
        F: FnMut() -> Fut,
        Fut: std::future::Future<Output = std::result::Result<T, store::StoreError>>,
    {
        let mut delays = CHECKPOINT_RETRIES.iter();
        loop {
            match write().await {
                Ok(value) => return Some(value),
                Err(error) => match delays.next() {
                    Some(delay) if !self.closed() => {
                        tracing::debug!(%error, what, "retrying a workflow checkpoint");
                        tokio::time::sleep(*delay).await;
                    }
                    _ => {
                        tracing::warn!(%error, what, "could not save a workflow checkpoint");
                        return None;
                    }
                },
            }
        }
    }

    /// Records a step's end and where the run goes. `Some(true)`: carry on;
    /// `Some(false)`: the run ended or is no longer active; `None`: the
    /// checkpoint could not be saved.
    async fn finish_step(
        &self,
        run: &RunRow,
        step: &StepRow,
        outcome: StepOutcome,
    ) -> Option<bool> {
        let terminal = outcome.run_status.is_terminal();
        let saved = self
            .durably("step result", || {
                self.inner
                    .store
                    .step_finished(&run.run_id, step, &outcome, self.now())
            })
            .await?;
        if saved {
            self.emit(
                WorkflowChangeReason::Run,
                Some(&run.workflow),
                Some(&run.run_id),
                None,
            );
        }
        Some(saved && !terminal)
    }

    /// [`Self::finish_step`] for work a `retry` may run again: a failure with
    /// attempts left saves when the next one starts instead of failing the
    /// run.
    async fn finish_attempt(
        &self,
        run: &RunRow,
        row: &StepRow,
        step: &definition::Step,
        outcome: StepOutcome,
    ) -> Option<bool> {
        let policy = step.retry.as_ref().filter(|policy| {
            outcome.run_status == WorkflowRunStatus::Failed && row.attempt < policy.attempts
        });
        let Some(policy) = policy else {
            return self.finish_step(run, row, outcome).await;
        };
        let wake_at = later(self.now(), policy.pause_after(row.attempt));
        let saved = self
            .durably("retry", || {
                self.inner
                    .store
                    .step_retry(&run.run_id, row, &outcome, wake_at, self.now())
            })
            .await?;
        if saved {
            self.emit(
                WorkflowChangeReason::Run,
                Some(&run.workflow),
                Some(&run.run_id),
                None,
            );
        }
        Some(saved)
    }

    /// Checkpoints that a step started and tells clients. `None` when it
    /// could not be saved, `Some(false)` when the run is no longer active.
    async fn begin_step(&self, run: &RunRow, row: &StepRow) -> Option<bool> {
        let started = self
            .durably("step start", || {
                self.inner.store.step_started(&run.run_id, row, self.now())
            })
            .await?;
        if started {
            self.emit(
                WorkflowChangeReason::Run,
                Some(&run.workflow),
                Some(&run.run_id),
                None,
            );
        }
        Some(started)
    }

    /// Waits until the run should be read again: something woke it, it was
    /// cancelled, or `until` came. The wall clock decides, and it is read at
    /// least once a minute, so a computer that slept, or whose clock was set,
    /// is not late by more. False when the driver is being dropped.
    async fn pause(
        &self,
        cancel: &watch::Receiver<bool>,
        wake: &Notify,
        until: Option<DateTime<Utc>>,
    ) -> bool {
        let mut cancel = cancel.clone();
        let nap = until
            .and_then(|at| (at - self.now()).to_std().ok())
            .unwrap_or_default()
            .clamp(Duration::from_millis(1), IDLE_WAKE);
        tokio::select! {
            () = wake.notified() => true,
            changed = cancel.changed() => changed.is_ok(),
            () = tokio::time::sleep(nap), if until.is_some() => true,
        }
    }

    /// Waits for the answer or the signal a step is open for, or ends the
    /// step when its time is up. The run is read again after either; `Some`
    /// ends the driver.
    async fn wait_for_outside(
        &self,
        run: &RunRow,
        row: &StepRow,
        timed_out: impl FnOnce() -> StepOutcome,
        cancel: &watch::Receiver<bool>,
        wake: &Notify,
    ) -> Option<DriveEnd> {
        if row.wake_at.is_some_and(|at| self.now() >= at) {
            // Refused by the store when an answer or a signal landed first.
            return match self.finish_step(run, row, timed_out()).await {
                Some(_) => None,
                None => Some(DriveEnd::Stranded),
            };
        }
        if self.pause(cancel, wake, row.wake_at).await {
            None
        } else {
            Some(DriveEnd::Held)
        }
    }

    /// How a wait that ran out ends its step.
    fn waited_out(
        step: &definition::Step,
        limit: Option<WaitLimit>,
        what: &str,
        index: usize,
    ) -> StepOutcome {
        let error = match limit {
            Some(limit) => format!("{what} within {}.", describe_duration(limit.timeout)),
            None => format!("{what} in time."),
        };
        if limit.is_some_and(|limit| limit.carry_on) {
            StepOutcome {
                status: WorkflowStepStatus::Skipped,
                error: Some(error),
                ..Self::succeeded(None, None, index)
            }
        } else {
            Self::failed(step, error, None, None, index)
        }
    }

    /// When a `sleep` step ends.
    fn sleep_end(
        &self,
        sleep: &SleepStep,
        context: &Context,
    ) -> std::result::Result<DateTime<Utc>, String> {
        let now = self.now();
        match sleep {
            SleepStep::For(duration) => {
                let duration = context.render(duration, Mode::Plain)?;
                definition::parse_wait(duration.trim())
                    .map(|wait| later(now, wait))
                    .map_err(|error| format!("`duration`: {error}"))
            }
            SleepStep::Until(until) => {
                let until = context.render(until, Mode::Plain)?;
                let at = definition::parse_moment(&until)
                    .map_err(|error| format!("`until`: {error}"))?;
                if at > later(now, definition::MAX_WAIT) {
                    return Err(format!(
                        "`until`: {at} is more than {} days away.",
                        definition::MAX_WAIT.as_secs() / 86_400
                    ));
                }
                Ok(at)
            }
        }
    }

    // ------------------------------------------------------------------
    // Child runs
    // ------------------------------------------------------------------

    /// Starts a `workflow` step's child and checkpoints the step as waiting
    /// for it. False when the run is no longer active.
    async fn start_child(
        &self,
        run: &RunRow,
        row: &mut StepRow,
        call: &CallStep,
        context: &Context,
    ) -> Result<bool> {
        let unsaved = || WorkflowError::Internal("the child run could not be saved".into());
        // The person may have retried the last attempt's run itself. Its work
        // counts: the step takes it over instead of starting everything again.
        if let Some(last) = self
            .inner
            .store
            .latest_child(&run.run_id, row.step_index)
            .await?
            && !matches!(
                last.status,
                WorkflowRunStatus::Failed | WorkflowRunStatus::Cancelled
            )
        {
            row.child_run_id = Some(last.run_id);
            return self.begin_step(run, row).await.ok_or_else(unsaved);
        }
        self.rescan().await;
        let (definition, source) = self.usable(&call.workflow)?;
        let above = self.names_above(run).await?;
        if above.contains(&call.workflow) {
            return Err(WorkflowError::Invalid(format!(
                "`{}` would run itself ({} → {}).",
                call.workflow,
                above.join(" → "),
                call.workflow
            )));
        }
        if above.len() >= MAX_NESTING {
            return Err(WorkflowError::Invalid(format!(
                "Workflows may run each other at most {MAX_NESTING} deep."
            )));
        }
        let mut values = BTreeMap::new();
        for (key, template) in &call.payload {
            let value = context
                .render(template, Mode::Plain)
                .map_err(|error| WorkflowError::Invalid(format!("`payload.{key}`: {error}")))?;
            values.insert(key.clone(), value);
        }
        let payload = Self::form_payload(&definition, &values)?;
        let parent = ParentRef {
            run_id: run.run_id.clone(),
            step_id: row.step_id.clone(),
            step_index: row.step_index,
        };
        let mut child = self.new_run(
            &definition,
            source,
            Value::Object(payload),
            &StartOptions {
                // What reached the parent can reach the child's prompts.
                untrusted: run.untrusted,
                tags: run.tags.clone(),
                parent: Some(parent.clone()),
                ..StartOptions::new(WorkflowTrigger::Workflow)
            },
        );
        child.subject = child.subject.or_else(|| run.subject.clone());
        {
            let _admission = self.inner.admit.lock().await;
            self.require_on()?;
            if let Some(reason) = self.queue_full(&definition).await? {
                return Err(WorkflowError::Conflict(reason));
            }
            row.child_run_id = Some(child.run_id.clone());
            let row = &*row;
            let saved = self
                .durably("child run", || {
                    self.inner
                        .store
                        .insert_child(&child, &parent, row, self.now())
                })
                .await
                .ok_or_else(unsaved)?;
            if !saved {
                return Ok(false);
            }
            self.pump_locked(&definition.name).await;
        }
        for started in [&child, run] {
            self.emit(
                WorkflowChangeReason::Run,
                Some(&started.workflow),
                Some(&started.run_id),
                None,
            );
        }
        Ok(true)
    }

    /// The workflows of a run and of every run above it, the topmost first.
    async fn names_above(&self, run: &RunRow) -> Result<Vec<String>> {
        let mut names = vec![run.workflow.clone()];
        let mut parent = run.parent.clone();
        while let Some(above) = parent {
            if names.len() > MAX_NESTING {
                break;
            }
            // A run above can be gone when a child is retried by itself long
            // after its parent ended.
            let Some(above) = self.inner.store.run(&above.run_id).await? else {
                break;
            };
            names.push(above.workflow);
            parent = above.parent;
        }
        names.reverse();
        Ok(names)
    }

    /// Whether a run, or a cancelled run below it, still has a command or a
    /// turn to stop.
    async fn still_stopping(&self, run_id: &WorkflowRunId) -> bool {
        if lock(&self.inner.drivers).contains_key(run_id) {
            return true;
        }
        self.child_still_stopping(run_id).await
    }

    async fn child_still_stopping(&self, run_id: &WorkflowRunId) -> bool {
        match self.inner.store.cancelled_below(run_id).await {
            Ok(below) => {
                let drivers = lock(&self.inner.drivers);
                below.iter().any(|run_id| drivers.contains_key(run_id))
            }
            Err(error) => {
                tracing::warn!(%error, run = %run_id, "could not read the runs a workflow run started");
                false
            }
        }
    }

    /// What a child run that ended well hands its parent: the reason it
    /// stopped, or its last step's output.
    async fn result_of(&self, child: &RunRow) -> Result<Option<String>> {
        if child.status == WorkflowRunStatus::Stopped {
            return Ok(child.detail.clone());
        }
        let steps = self.inner.store.steps(&child.run_id).await?;
        Ok(steps
            .into_iter()
            .rev()
            .filter(|step| step.status == Some(WorkflowStepStatus::Succeeded))
            .find_map(|step| step.output))
    }

    /// [`Self::finish_step`] for a step that ends the driver's work.
    async fn finish_and_end(&self, run: &RunRow, step: &StepRow, outcome: StepOutcome) -> DriveEnd {
        match self.finish_step(run, step, outcome).await {
            Some(_) => DriveEnd::Ended(run.workflow.clone()),
            None => DriveEnd::Stranded,
        }
    }

    fn failed(
        step: &definition::Step,
        error: String,
        output: Option<String>,
        exit_code: Option<i32>,
        index: usize,
    ) -> StepOutcome {
        StepOutcome {
            status: WorkflowStepStatus::Failed,
            output,
            exit_code,
            choice: None,
            detail: Some(format!("Step `{}` failed: {error}", step.id)),
            error: Some(error),
            run_status: WorkflowRunStatus::Failed,
            next_index: index,
        }
    }

    fn succeeded(output: Option<String>, exit_code: Option<i32>, index: usize) -> StepOutcome {
        StepOutcome {
            status: WorkflowStepStatus::Succeeded,
            output,
            exit_code,
            choice: None,
            error: None,
            run_status: WorkflowRunStatus::Running,
            next_index: index + 1,
            detail: None,
        }
    }

    /// Stops an agent step's turn and waits until it has ended, so the run's
    /// slot is never handed on while the agent can still change the project.
    ///
    /// A harness may only queue the stop (Claude Code writes it for its
    /// writer task), so the turn is watched rather than assumed over. While
    /// it keeps running, the stop is sent again and the run's detail says
    /// why it is still stopping. `false` when the daemon is stopping.
    async fn halt_agent(
        &self,
        run_id: &WorkflowRunId,
        workflow: &str,
        work: &AgentWork,
        cancel: &watch::Receiver<bool>,
        lookup_error: Option<&str>,
    ) -> bool {
        let mut cancel = cancel.clone();
        let mut noted = false;
        // No resume continues the turn while it is being stopped, even one a
        // resync retry restores; the stop cancels it instead (ADR-152).
        self.inner.agents.hold_resumes(work);
        loop {
            let stopped = self.inner.agents.stop(work).await;
            match self
                .inner
                .agents
                .settle(work, &mut cancel, STOP_PATIENCE)
                .await
            {
                None => return false,
                Some(true) => {
                    self.inner.agents.release_resumes(work);
                    if noted {
                        self.note(run_id, workflow, None).await;
                    }
                    return true;
                }
                Some(false) => {
                    let detail = match stopped {
                        Err(error) => {
                            tracing::warn!(%error, run = %run_id, "a workflow agent turn could not be stopped");
                            format!(
                                "Stopping the agent's turn failed: {error}. rein keeps trying, and the next run starts once the turn ends."
                            )
                        }
                        Ok(()) => "The agent's turn has not stopped yet. The next run starts once it ends."
                            .to_owned(),
                    };
                    let detail = match lookup_error {
                        Some(reason) => {
                            format!("Could not confirm the agent's status: {reason}. {detail}")
                        }
                        None => detail,
                    };
                    self.note(run_id, workflow, Some(detail)).await;
                    noted = true;
                }
            }
        }
    }

    /// Replaces a run's detail while its agent turn is stopping; `None`
    /// puts back what the run's status says on its own.
    async fn note(&self, run_id: &WorkflowRunId, workflow: &str, detail: Option<String>) {
        let detail = match detail {
            Some(detail) => Some(detail),
            None => match self.inner.store.run(run_id).await {
                Ok(Some(row)) if row.status == WorkflowRunStatus::Cancelled => {
                    Some(CANCELLED.to_owned())
                }
                _ => None,
            },
        };
        match self
            .inner
            .store
            .set_detail(run_id, detail.as_deref(), self.now())
            .await
        {
            Ok(()) => self.emit(
                WorkflowChangeReason::Run,
                Some(workflow),
                Some(run_id),
                None,
            ),
            Err(error) => {
                tracing::warn!(%error, run = %run_id, "could not note why a workflow run is still stopping");
            }
        }
    }

    /// Whether this run's driver has been told to stop.
    fn cancelled(cancel: &watch::Receiver<bool>, shell_cancel: &AtomicBool) -> bool {
        *cancel.borrow() || shell_cancel.load(Ordering::SeqCst)
    }

    /// Runs one run's steps until it ends, waits forever, is cancelled or
    /// workflows are turned off.
    async fn drive(
        &self,
        run_id: &WorkflowRunId,
        cancel: watch::Receiver<bool>,
        wake: Arc<Notify>,
        shell_cancel: Arc<AtomicBool>,
    ) -> DriveEnd {
        loop {
            if self.closed() || !self.enabled() {
                return DriveEnd::Held;
            }
            let run = match self.inner.store.run(run_id).await {
                Ok(Some(run)) => run,
                Ok(None) => return DriveEnd::Held,
                Err(error) => {
                    tracing::warn!(%error, run = %run_id, "could not read a workflow run");
                    return DriveEnd::Stranded;
                }
            };
            let ended = DriveEnd::Ended(run.workflow.clone());
            if run.status.is_terminal() {
                // A run cancelled with the runs it started keeps its slot
                // until their commands and turns have ended too.
                while run.status == WorkflowRunStatus::Cancelled
                    && self.child_still_stopping(run_id).await
                {
                    if self.closed() {
                        return DriveEnd::Held;
                    }
                    tokio::time::sleep(CHILD_STOP_CHECK).await;
                }
                return ended;
            }
            if run.status == WorkflowRunStatus::Queued {
                return DriveEnd::Held;
            }
            let definition = match definition::parse(&run.workflow, &run.definition) {
                Ok(definition) => definition,
                Err(error) => {
                    let detail =
                        format!("The definition this run started with cannot be read: {error}");
                    let saved = self
                        .durably("run end", || {
                            self.inner.store.finish(
                                run_id,
                                WorkflowRunStatus::Failed,
                                Some(detail.clone()),
                                self.now(),
                            )
                        })
                        .await;
                    if saved.is_none() {
                        return DriveEnd::Stranded;
                    }
                    self.emit(
                        WorkflowChangeReason::Run,
                        Some(&run.workflow),
                        Some(run_id),
                        None,
                    );
                    return ended;
                }
            };
            let index = run.step_index;
            let Some(step) = definition.steps.get(index) else {
                let saved = self
                    .durably("run end", || {
                        self.inner.store.finish(
                            run_id,
                            WorkflowRunStatus::Succeeded,
                            None,
                            self.now(),
                        )
                    })
                    .await;
                if saved.is_none() {
                    return DriveEnd::Stranded;
                }
                self.emit(
                    WorkflowChangeReason::Run,
                    Some(&run.workflow),
                    Some(run_id),
                    None,
                );
                return ended;
            };
            let rows = match self.inner.store.steps(run_id).await {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::warn!(%error, run = %run_id, "could not read workflow steps");
                    return DriveEnd::Stranded;
                }
            };
            let context = Self::context(&run, &rows);
            let existing = rows.iter().find(|row| row.step_index == index).cloned();
            let mut row = existing.clone().unwrap_or_else(|| StepRow {
                step_index: index,
                step_id: step.id.clone(),
                kind: Some(step.kind()),
                ..StepRow::default()
            });

            if existing.is_none()
                && let Some(condition) = &step.condition
            {
                let holds = evaluate(condition, &context);
                match holds {
                    Ok(true) => {}
                    Ok(false) => {
                        let outcome = StepOutcome {
                            status: WorkflowStepStatus::Skipped,
                            ..Self::succeeded(None, None, index)
                        };
                        match self.finish_step(&run, &row, outcome).await {
                            Some(true) => continue,
                            Some(false) => return ended,
                            None => return DriveEnd::Stranded,
                        }
                    }
                    Err(error) => {
                        return self
                            .finish_and_end(
                                &run,
                                &row,
                                Self::failed(step, error, None, None, index),
                            )
                            .await;
                    }
                }
            }

            // A failed attempt with another to come: wait for its time, then
            // start over as a new attempt.
            let existing = match existing {
                Some(failed)
                    if step.retry.is_some()
                        && failed.status == Some(WorkflowStepStatus::Waiting) =>
                {
                    if failed.wake_at.is_some_and(|at| self.now() < at) {
                        if !self.pause(&cancel, &wake, failed.wake_at).await {
                            return DriveEnd::Held;
                        }
                        continue;
                    }
                    row = StepRow {
                        step_index: index,
                        step_id: step.id.clone(),
                        kind: Some(step.kind()),
                        attempt: failed.attempt.max(1) + 1,
                        ..StepRow::default()
                    };
                    None
                }
                existing => existing,
            };
            row.attempt = row.attempt.max(1);

            match &step.action {
                Action::Stop { reason } => {
                    let reason = context
                        .render(reason, Mode::Plain)
                        .unwrap_or_else(|error| error);
                    let outcome = StepOutcome {
                        run_status: WorkflowRunStatus::Stopped,
                        detail: Some(reason.clone()),
                        ..Self::succeeded(Some(reason), None, index)
                    };
                    return self.finish_and_end(&run, &row, outcome).await;
                }
                Action::Shell(shell) => {
                    if existing.as_ref().and_then(|row| row.status)
                        == Some(WorkflowStepStatus::Running)
                    {
                        // The daemon stopped while this command ran.
                        let saved = self
                            .durably("interruption", || {
                                self.inner.store.interrupt(
                                    run_id,
                                    index,
                                    "The daemon stopped while this command ran, so whether it finished is unknown. Retry runs it again.",
                                    self.now(),
                                )
                            })
                            .await;
                        if saved.is_none() {
                            return DriveEnd::Stranded;
                        }
                        self.emit(
                            WorkflowChangeReason::Run,
                            Some(&run.workflow),
                            Some(run_id),
                            None,
                        );
                        return ended;
                    }
                    let mut env = BTreeMap::new();
                    let mut render_error = None;
                    for (key, value) in &shell.env {
                        match context.render(value, Mode::Plain) {
                            Ok(value) => {
                                env.insert(key.clone(), value);
                            }
                            Err(error) => render_error = Some(format!("`env.{key}`: {error}")),
                        }
                    }
                    let stdin = match shell
                        .stdin
                        .as_deref()
                        .map(|stdin| context.render(stdin, Mode::Plain))
                    {
                        None => None,
                        Some(Ok(stdin)) => Some(stdin),
                        Some(Err(error)) => {
                            render_error = Some(format!("`stdin`: {error}"));
                            None
                        }
                    };
                    if let Some(error) = render_error {
                        return self
                            .finish_and_end(
                                &run,
                                &row,
                                Self::failed(step, error, None, None, index),
                            )
                            .await;
                    }
                    env.insert("REIN_WORKFLOW".into(), run.workflow.clone());
                    env.insert("REIN_RUN_ID".into(), run.run_id.0.clone());
                    env.insert("REIN_STEP".into(), step.id.clone());
                    row.status = Some(WorkflowStepStatus::Running);
                    row.started_at = Some(self.now());
                    let started = self
                        .durably("step start", || {
                            self.inner.store.step_started(run_id, &row, self.now())
                        })
                        .await;
                    match started {
                        Some(true) => {}
                        Some(false) => return ended,
                        None => return DriveEnd::Stranded,
                    }
                    self.emit(
                        WorkflowChangeReason::Run,
                        Some(&run.workflow),
                        Some(run_id),
                        None,
                    );
                    // A cancel that landed after the checkpoint set the flag
                    // already; nothing ever clears it, so the command never
                    // starts.
                    if Self::cancelled(&cancel, &shell_cancel) {
                        return ended;
                    }
                    let job = shell::ShellJob {
                        shell: shell.shell,
                        command: shell.command.clone(),
                        dir: PathBuf::from(expand_home(&shell.project)),
                        env,
                        stdin,
                        timeout: shell.timeout,
                    };
                    let flag = Arc::clone(&shell_cancel);
                    let end = tokio::task::spawn_blocking(move || shell::run_blocking(&job, &flag))
                        .await
                        .unwrap_or_else(|error| shell::ShellEnd::Failed(error.to_string()));
                    // `continue_on_error` is for the last attempt; the ones
                    // before it are worth trying again.
                    let last = step
                        .retry
                        .as_ref()
                        .is_none_or(|policy| row.attempt >= policy.attempts);
                    let outcome = match end {
                        shell::ShellEnd::Exited { code, output } => {
                            if code == 0 || (shell.continue_on_error && last) {
                                Self::succeeded(Some(output), Some(code), index)
                            } else {
                                Self::failed(
                                    step,
                                    format!("The command exited with code {code}."),
                                    Some(output),
                                    Some(code),
                                    index,
                                )
                            }
                        }
                        shell::ShellEnd::TimedOut { output } => Self::failed(
                            step,
                            format!(
                                "The command ran longer than its {} limit and was ended.",
                                describe_duration(shell.timeout)
                            ),
                            Some(output),
                            None,
                            index,
                        ),
                        shell::ShellEnd::Cancelled => return ended,
                        shell::ShellEnd::Failed(error) => {
                            Self::failed(step, error, None, None, index)
                        }
                    };
                    match self.finish_attempt(&run, &row, step, outcome).await {
                        Some(true) => {}
                        Some(false) => return ended,
                        None => return DriveEnd::Stranded,
                    }
                }
                Action::Agent(agent) => {
                    let turn = agent_drive::AgentTurn {
                        run: &run,
                        step,
                        agent,
                        context: &context,
                        cancel: &cancel,
                        shell_cancel: &shell_cancel,
                    };
                    if let Some(end) = self.drive_agent(turn, existing.as_ref(), row).await {
                        return end;
                    }
                }
                Action::Ask(ask) => {
                    if existing.as_ref().and_then(|row| row.status)
                        != Some(WorkflowStepStatus::Waiting)
                    {
                        let title = context.render(&ask.title, Mode::Plain);
                        let body = ask
                            .body
                            .as_deref()
                            .map(|body| context.render(body, Mode::Plain));
                        let (title, body) = match (title, body.transpose()) {
                            (Ok(title), Ok(body)) => (title, body),
                            (Err(error), _) | (_, Err(error)) => {
                                return self
                                    .finish_and_end(
                                        &run,
                                        &row,
                                        Self::failed(step, error, None, None, index),
                                    )
                                    .await;
                            }
                        };
                        row.status = Some(WorkflowStepStatus::Waiting);
                        row.ask_title = Some(title);
                        row.ask_body = body;
                        row.ask_choices = ask.choices.clone();
                        row.started_at = Some(self.now());
                        row.wake_at = ask.limit.map(|limit| later(self.now(), limit.timeout));
                        let started = self
                            .durably("question", || {
                                self.inner.store.step_started(run_id, &row, self.now())
                            })
                            .await;
                        match started {
                            Some(true) => {}
                            // Cancelled, or an answer moved the run on since
                            // it was read above: read it again.
                            Some(false) => continue,
                            None => return DriveEnd::Stranded,
                        }
                        let mut waiting = run.clone();
                        waiting.status = WorkflowRunStatus::Waiting;
                        self.emit(
                            WorkflowChangeReason::Ask,
                            Some(&run.workflow),
                            Some(run_id),
                            Self::ask_of(&waiting, &row),
                        );
                    }
                    // Wait for an answer (the store moves the run on) or a
                    // cancel (the store ends it); either is re-read above.
                    let timed_out = || Self::waited_out(step, ask.limit, "Nobody answered", index);
                    if let Some(end) = self
                        .wait_for_outside(&run, &row, timed_out, &cancel, &wake)
                        .await
                    {
                        return end;
                    }
                }
                Action::Signal(signal) => {
                    if existing.as_ref().and_then(|row| row.status)
                        != Some(WorkflowStepStatus::Waiting)
                    {
                        row.status = Some(WorkflowStepStatus::Waiting);
                        row.started_at = Some(self.now());
                        row.wake_at = signal.limit.map(|limit| later(self.now(), limit.timeout));
                        row.signal = Some(SignalSpec {
                            name: signal.name.clone(),
                            fields: signal.fields.clone(),
                        });
                        // One that came early is taken in the same write, so
                        // the run is read again before it waits. So it is
                        // when the step was not started: the run was
                        // cancelled, or a signal moved it on since it was
                        // read above.
                        match self.begin_step(&run, &row).await {
                            Some(_) => continue,
                            None => return DriveEnd::Stranded,
                        }
                    }
                    let what = format!("The signal `{}` did not arrive", signal.name);
                    let timed_out = || Self::waited_out(step, signal.limit, &what, index);
                    if let Some(end) = self
                        .wait_for_outside(&run, &row, timed_out, &cancel, &wake)
                        .await
                    {
                        return end;
                    }
                }
                Action::Sleep(sleep) => {
                    let Some(until) = existing.as_ref().and_then(|row| row.wake_at) else {
                        let until = match self.sleep_end(sleep, &context) {
                            Ok(until) => until,
                            Err(error) => {
                                return self
                                    .finish_and_end(
                                        &run,
                                        &row,
                                        Self::failed(step, error, None, None, index),
                                    )
                                    .await;
                            }
                        };
                        row.status = Some(WorkflowStepStatus::Waiting);
                        row.started_at = Some(self.now());
                        row.wake_at = Some(until);
                        match self.begin_step(&run, &row).await {
                            Some(true) => continue,
                            Some(false) => return ended,
                            None => return DriveEnd::Stranded,
                        }
                    };
                    if self.now() < until {
                        if !self.pause(&cancel, &wake, Some(until)).await {
                            return DriveEnd::Held;
                        }
                        continue;
                    }
                    match self
                        .finish_step(&run, &row, Self::succeeded(None, None, index))
                        .await
                    {
                        Some(true) => {}
                        Some(false) => return ended,
                        None => return DriveEnd::Stranded,
                    }
                }
                Action::Workflow(call) => {
                    let Some(child_id) = existing.as_ref().and_then(|row| row.child_run_id.clone())
                    else {
                        row.status = Some(WorkflowStepStatus::Running);
                        row.started_at = Some(self.now());
                        row.wake_at = call.timeout.map(|limit| later(self.now(), limit));
                        match self.start_child(&run, &mut row, call, &context).await {
                            Ok(true) => continue,
                            Ok(false) => return ended,
                            Err(WorkflowError::Off) => return DriveEnd::Held,
                            Err(WorkflowError::Internal(error)) => {
                                tracing::warn!(%error, run = %run_id, "could not start a workflow's child run");
                                return DriveEnd::Stranded;
                            }
                            Err(error) => {
                                row.wake_at = None;
                                let outcome =
                                    Self::failed(step, error.to_string(), None, None, index);
                                match self.finish_attempt(&run, &row, step, outcome).await {
                                    Some(true) => continue,
                                    Some(false) => return ended,
                                    None => return DriveEnd::Stranded,
                                }
                            }
                        }
                    };
                    let child = match self.inner.store.run(&child_id).await {
                        Ok(child) => child,
                        Err(error) => {
                            tracing::warn!(%error, run = %run_id, "could not read a workflow's child run");
                            return DriveEnd::Stranded;
                        }
                    };
                    let overdue = row.wake_at.is_some_and(|at| self.now() >= at);
                    let soon = later(self.now(), CHILD_STOP_CHECK);
                    let ended_child = child
                        .as_ref()
                        .is_some_and(|child| child.status.is_terminal());
                    if ended_child && self.still_stopping(&child_id).await {
                        // The next step must not start beside a command or a
                        // turn that is still being stopped.
                        if !self.pause(&cancel, &wake, Some(soon)).await {
                            return DriveEnd::Held;
                        }
                        continue;
                    }
                    let outcome = match child {
                        None => Self::failed(
                            step,
                            format!("Its run {child_id} is no longer on this computer."),
                            None,
                            None,
                            index,
                        ),
                        Some(child) if !child.status.is_terminal() => {
                            let mut until = row.wake_at;
                            if overdue {
                                match self.cancel(&child_id).await {
                                    // Ended, or it did by itself just now.
                                    Ok(()) | Err(WorkflowError::Conflict(_)) => continue,
                                    Err(error) => {
                                        tracing::warn!(%error, run = %child_id, "could not cancel an overdue child run");
                                        until = Some(soon);
                                    }
                                }
                            }
                            if !self.pause(&cancel, &wake, until).await {
                                return DriveEnd::Held;
                            }
                            continue;
                        }
                        Some(child) => {
                            // Saved first: once the step has its output, a
                            // prompt could already read it.
                            if child.untrusted
                                && !run.untrusted
                                && self
                                    .durably("trust", || self.inner.store.mark_untrusted(run_id))
                                    .await
                                    .is_none()
                            {
                                return DriveEnd::Stranded;
                            }
                            match child.status {
                                WorkflowRunStatus::Cancelled if overdue => Self::failed(
                                    step,
                                    format!(
                                        "{} ran longer than its {} limit and was cancelled.",
                                        child.title,
                                        describe_duration(call.timeout.unwrap_or_default())
                                    ),
                                    None,
                                    None,
                                    index,
                                ),
                                WorkflowRunStatus::Cancelled => {
                                    // Someone's decision, not a failure to
                                    // try again.
                                    let error = format!("{} was cancelled.", child.title);
                                    return self
                                        .finish_and_end(
                                            &run,
                                            &row,
                                            Self::failed(step, error, None, None, index),
                                        )
                                        .await;
                                }
                                WorkflowRunStatus::Failed => Self::failed(
                                    step,
                                    format!(
                                        "{} failed. {}",
                                        child.title,
                                        child.detail.unwrap_or_default()
                                    )
                                    .trim_end()
                                    .to_owned(),
                                    None,
                                    None,
                                    index,
                                ),
                                _ => match self.result_of(&child).await {
                                    Ok(output) => Self::succeeded(output, None, index),
                                    Err(error) => {
                                        tracing::warn!(%error, run = %child_id, "could not read a child run's result");
                                        return DriveEnd::Stranded;
                                    }
                                },
                            }
                        }
                    };
                    match self.finish_attempt(&run, &row, step, outcome).await {
                        Some(true) => {}
                        Some(false) => return ended,
                        None => return DriveEnd::Stranded,
                    }
                }
            }
        }
    }

    // ------------------------------------------------------------------
    // Triggers
    // ------------------------------------------------------------------

    async fn runner(&self) {
        loop {
            if self.closed() {
                return;
            }
            if self.inner.dirty.swap(false, Ordering::Relaxed) {
                tokio::time::sleep(RELOAD_SETTLE).await;
                self.inner.dirty.store(false, Ordering::Relaxed);
                self.rescan().await;
            }
            let next = self.fire_due_schedules().await;
            let wait = next
                .and_then(|at| (at - self.now()).to_std().ok())
                .unwrap_or(Duration::ZERO)
                .min(IDLE_WAKE);
            let wait = if next.is_none() {
                IDLE_WAKE
            } else {
                wait.max(Duration::from_millis(50))
            };
            tokio::select! {
                _ = tokio::time::sleep(wait) => {}
                _ = self.inner.runner_wake.notified() => {}
            }
        }
    }

    /// Starts every scheduled workflow whose slot has come and returns the
    /// soonest next slot. A slot more than ten minutes late is skipped.
    ///
    /// A due slot's run and the schedule's next slot are saved in one write,
    /// so a restart can neither start a slot twice nor lose it. A start that
    /// cannot be saved leaves the slot due and is tried again shortly, until
    /// the slot is too late.
    pub(crate) async fn fire_due_schedules(&self) -> Option<DateTime<Utc>> {
        if !self.enabled() || self.closed() {
            return None;
        }
        let scheduled: Vec<(Arc<Definition>, String)> = lock(&self.inner.defs)
            .values()
            .filter_map(|entry| {
                entry
                    .result
                    .as_ref()
                    .ok()
                    .filter(|definition| definition.trigger.schedule.is_some())
                    .map(|definition| (Arc::clone(definition), entry.source.clone()))
            })
            .collect();
        let mut soonest: Option<DateTime<Utc>> = None;
        for (definition, source) in scheduled {
            let Some(spec) = &definition.trigger.schedule else {
                continue;
            };
            let (zone, zone_name) = match &definition.trigger.timezone {
                Some(name) => match crate::schedules::parse_timezone(name) {
                    Ok(zone) => (zone, name.clone()),
                    Err(_) => continue,
                },
                None => crate::schedules::daemon_timezone(),
            };
            let key = format!("{spec:?}|{zone_name}");
            let now = self.now();
            let Ok(trigger) = self.inner.store.trigger(&definition.name).await else {
                continue;
            };
            let next_slot = |anchor: DateTime<Utc>| ScheduleSlot {
                key: key.clone(),
                anchor: Some(anchor),
                next_at: crate::schedules::next_after(spec, zone, anchor, now)
                    .ok()
                    .flatten(),
            };
            let due = match trigger.next_at {
                Some(next_at) if trigger.schedule_key.as_deref() == Some(key.as_str()) => next_at,
                _ => {
                    // A new or changed schedule only arms its next slot.
                    let anchor = if trigger.schedule_key.as_deref() == Some(key.as_str()) {
                        trigger.anchor.unwrap_or(now)
                    } else {
                        now
                    };
                    let slot = next_slot(anchor);
                    if let Err(error) = self.inner.store.set_schedule(&definition.name, &slot).await
                    {
                        tracing::warn!(%error, "could not save a workflow's next slot");
                    }
                    soonest = min_time(soonest, slot.next_at);
                    continue;
                }
            };
            if due > now {
                soonest = min_time(soonest, Some(due));
                continue;
            }
            let slot = next_slot(trigger.anchor.unwrap_or(now));
            if now - due > chrono::Duration::minutes(MISSED_SLOT_GRACE_MINUTES) {
                tracing::info!(workflow = %definition.name, slot = %due, "skipping a scheduled workflow slot missed by more than ten minutes");
                if let Err(error) = self.inner.store.set_schedule(&definition.name, &slot).await {
                    tracing::warn!(%error, "could not save a workflow's next slot");
                }
                soonest = min_time(soonest, slot.next_at);
                continue;
            }
            let mut payload = Self::defaults(&definition);
            payload.retain(|_, value| !value.is_null());
            let started = self
                .create_run(
                    &definition,
                    source,
                    Value::Object(payload),
                    StartOptions {
                        slot: Some(slot.clone()),
                        ..StartOptions::new(WorkflowTrigger::Schedule)
                    },
                )
                .await;
            match started {
                // Started, or recorded as a run that could not start; either
                // way the slot moved on with it.
                Ok(_) | Err(WorkflowError::Conflict(_)) => {
                    soonest = min_time(soonest, slot.next_at);
                }
                Err(error) => {
                    tracing::warn!(%error, workflow = %definition.name, "a scheduled workflow run did not start; trying again shortly");
                    soonest = min_time(
                        soonest,
                        Some(now + chrono::Duration::from_std(SCHEDULE_RETRY).unwrap_or_default()),
                    );
                }
            }
        }
        soonest
    }

    async fn webhook_secret(&self, workflow: &str, rotate: bool) -> Result<String> {
        if !rotate && let Some(secret) = self.inner.store.trigger(workflow).await?.webhook_secret {
            return Ok(secret);
        }
        let candidate = crate::auth::generate_token();
        if rotate {
            self.inner
                .store
                .rotate_webhook_secret(workflow, &candidate)
                .await?;
            return Ok(candidate);
        }
        Ok(self
            .inner
            .store
            .ensure_webhook_secret(workflow, &candidate)
            .await?)
    }

    fn webhook_workflow(&self, workflow: &str) -> Result<()> {
        let (definition, _) = self.usable(workflow)?;
        if !definition.trigger.webhook {
            return Err(WorkflowError::Invalid(format!(
                "{workflow}.toml has no webhook. Add `webhook = true` under `[trigger]`."
            )));
        }
        Ok(())
    }

    /// A workflow's webhook path, for an admin.
    pub async fn webhook_path(&self, workflow: &str) -> Result<String> {
        self.webhook_workflow(workflow)?;
        Ok(format!(
            "{WEBHOOK_PREFIX}{}",
            self.webhook_secret(workflow, false).await?
        ))
    }

    /// Replaces a workflow's webhook path.
    pub async fn rotate_webhook(&self, workflow: &str) -> Result<String> {
        self.webhook_workflow(workflow)?;
        Ok(format!(
            "{WEBHOOK_PREFIX}{}",
            self.webhook_secret(workflow, true).await?
        ))
    }

    /// Checks a delivery's secret path and takes a rate slot before the body
    /// is read.
    pub async fn begin_webhook(&self, secret: &str) -> WebhookStart {
        if !self.enabled() || self.closed() {
            return WebhookStart::NotFound;
        }
        let Ok(secrets) = self.inner.store.webhook_secrets().await else {
            return WebhookStart::NotFound;
        };
        let Some(workflow) = secrets
            .into_iter()
            .find(|(_, stored)| crate::schedules::constant_time_eq(stored, secret))
            .map(|(workflow, _)| workflow)
        else {
            return WebhookStart::NotFound;
        };
        if self.webhook_workflow(&workflow).is_err() {
            return WebhookStart::NotFound;
        }
        let now = Instant::now();
        let mut deliveries = lock(&self.inner.deliveries);
        let window = deliveries.entry(workflow.clone()).or_default();
        while window
            .front()
            .is_some_and(|at| now.duration_since(*at) >= Duration::from_secs(60))
        {
            window.pop_front();
        }
        if window.len() >= rein_protocol::WEBHOOK_RATE_LIMIT_PER_MINUTE as usize {
            return WebhookStart::RateLimited;
        }
        window.push_back(now);
        WebhookStart::Start(workflow)
    }

    /// Starts a run from a delivery. The request is sanitized (secret path,
    /// credential headers and token-shaped values removed) before it becomes
    /// the payload, and the payload is marked untrusted.
    pub async fn deliver_webhook(
        &self,
        workflow: &str,
        request: &crate::schedules::WebhookRequest,
    ) -> Result<WorkflowRunSummary> {
        let (definition, source) = self.usable(workflow)?;
        let Some(secret) = request.secret.as_deref() else {
            return Err(WorkflowError::NotFound(
                "No workflow owns this webhook path.".into(),
            ));
        };
        let safe = crate::schedules::sanitize_webhook_request(request);
        let body = serde_json::from_str::<Value>(&safe.body)
            .unwrap_or_else(|_| Value::String(safe.body.clone()));
        let mut payload = Self::defaults(&definition);
        payload.insert("body".into(), body);
        payload.insert(
            "headers".into(),
            Value::Object(
                safe.headers
                    .into_iter()
                    .map(|(name, value)| (name, Value::String(value)))
                    .collect(),
            ),
        );
        payload.insert(
            "query".into(),
            Value::Object(
                safe.query
                    .into_iter()
                    .map(|(name, value)| (name, Value::String(value)))
                    .collect(),
            ),
        );
        self.create_run(
            &definition,
            source,
            Value::Object(payload),
            StartOptions {
                untrusted: true,
                webhook_secret: Some(secret),
                ..StartOptions::new(WorkflowTrigger::Webhook)
            },
        )
        .await
    }
}

fn min_time(left: Option<DateTime<Utc>>, right: Option<DateTime<Utc>>) -> Option<DateTime<Utc>> {
    match (left, right) {
        (Some(left), Some(right)) => Some(left.min(right)),
        (left, right) => left.or(right),
    }
}

/// What is left of an agent step's `limit` at `now`, counted from the step's
/// stored start; the whole limit for a step with no start on record.
fn remaining_time(limit: Duration, started: Option<DateTime<Utc>>, now: DateTime<Utc>) -> Duration {
    let Some(started) = started else {
        return limit;
    };
    let spent = (now - started).to_std().unwrap_or(Duration::ZERO);
    limit.saturating_sub(spent)
}

/// `after` past `from`. The waits it is given are bounded far below what
/// overflows a date.
fn later(from: DateTime<Utc>, after: Duration) -> DateTime<Utc> {
    chrono::Duration::from_std(after)
        .ok()
        .and_then(|after| from.checked_add_signed(after))
        .unwrap_or(from)
}

/// Checks a key a sender chose; an empty one counts as none.
fn sender_key(what: &str, key: Option<String>) -> Result<Option<String>> {
    match key.map(|key| key.trim().to_owned()) {
        Some(key)
            if key.chars().count() > MAX_SENDER_KEY_CHARS || key.chars().any(char::is_control) =>
        {
            Err(WorkflowError::Invalid(format!(
                "The {what} must be one line of at most {MAX_SENDER_KEY_CHARS} characters."
            )))
        }
        key => Ok(key.filter(|key| !key.is_empty())),
    }
}

/// Whether two JSON texts say the same, whatever the order of their keys.
fn same_json(left: &str, right: &str) -> bool {
    left == right
        || matches!(
            (
                serde_json::from_str::<Value>(left),
                serde_json::from_str::<Value>(right),
            ),
            (Ok(left), Ok(right)) if left == right
        )
}

/// Checks a signal's payload against the fields its step declares.
fn check_signal(
    fields: &[WorkflowSignalField],
    payload: &Map<String, Value>,
) -> std::result::Result<(), String> {
    if let Some(unknown) = payload
        .keys()
        .find(|key| !fields.iter().any(|field| &field.name == *key))
    {
        return Err(format!("`{unknown}` is not a field of this signal."));
    }
    for field in fields {
        let value = match payload.get(&field.name) {
            None if field.required => return Err(format!("`{}` is required.", field.name)),
            None => continue,
            Some(Value::Null) if !field.required => continue,
            Some(value) => value,
        };
        let (fits, wanted) = match field.kind {
            WorkflowSignalFieldKind::String => (value.is_string(), "text"),
            WorkflowSignalFieldKind::Number => (value.is_number(), "a number"),
            WorkflowSignalFieldKind::Integer => {
                (value.is_i64() || value.is_u64(), "a whole number")
            }
            WorkflowSignalFieldKind::Boolean => (value.is_boolean(), "true or false"),
            WorkflowSignalFieldKind::Json => (true, ""),
        };
        if !fits {
            return Err(format!("`{}` must be {wanted}.", field.name));
        }
    }
    Ok(())
}

fn describe_duration(duration: Duration) -> String {
    let seconds = duration.as_secs();
    if seconds % 3600 == 0 {
        format!("{}h", seconds / 3600)
    } else if seconds % 60 == 0 {
        format!("{}m", seconds / 60)
    } else {
        format!("{seconds}s")
    }
}

fn evaluate(
    condition: &definition::Condition,
    context: &Context,
) -> std::result::Result<bool, String> {
    let value = context.render(&condition.value, Mode::Plain)?;
    let operand = context.render(&condition.operand, Mode::Plain)?;
    let (value, operand) = (value.trim(), operand.trim());
    Ok(match condition.op {
        ConditionOp::Equals => value == operand,
        ConditionOp::NotEquals => value != operand,
        ConditionOp::Contains => value.contains(operand),
        ConditionOp::NotContains => !value.contains(operand),
    })
}

/// Reads every `*.toml` file directly in `dir`. Dot-files and folders are
/// ignored.
fn read_definitions(dir: &Path) -> BTreeMap<String, Loaded> {
    let mut out = BTreeMap::new();
    let Ok(entries) = std::fs::read_dir(dir) else {
        return out;
    };
    for entry in entries.flatten() {
        let path = entry.path();
        let Some(file) = path
            .file_name()
            .and_then(|name| name.to_str())
            .map(str::to_owned)
        else {
            continue;
        };
        if file.starts_with('.') || !file.ends_with(".toml") {
            continue;
        }
        if !entry.file_type().is_ok_and(|kind| kind.is_file()) {
            continue;
        }
        let name = file.trim_end_matches(".toml").to_owned();
        let too_big = entry
            .metadata()
            .is_ok_and(|meta| meta.len() > definition::MAX_FILE_BYTES as u64);
        let (source, result) = if too_big {
            (
                String::new(),
                Err(format!(
                    "The file is larger than {} KiB.",
                    definition::MAX_FILE_BYTES / 1024
                )),
            )
        } else {
            match std::fs::read_to_string(&path) {
                Ok(source) => {
                    let result = definition::parse(&name, &source).map(Arc::new);
                    (source, result)
                }
                Err(error) => (
                    String::new(),
                    Err(format!("The file could not be read: {error}")),
                ),
            }
        };
        out.insert(
            name,
            Loaded {
                file,
                source,
                result,
            },
        );
    }
    check_calls(&mut out);
    out
}

/// Refuses a file whose `workflow` steps name a workflow that is not there,
/// or lead back to itself. A child whose own file is broken is only reported
/// on that file; the step fails until it is fixed.
fn check_calls(loaded: &mut BTreeMap<String, Loaded>) {
    let calls: BTreeMap<String, Vec<(String, String)>> = loaded
        .iter()
        .filter_map(|(name, entry)| {
            let definition = entry.result.as_ref().ok()?;
            let calls = definition
                .steps
                .iter()
                .filter_map(|step| match &step.action {
                    Action::Workflow(call) => Some((step.id.clone(), call.workflow.clone())),
                    _ => None,
                })
                .collect();
            Some((name.clone(), calls))
        })
        .collect();
    for (name, steps) in &calls {
        let problem = steps.iter().find_map(|(step, child)| {
            if !loaded.contains_key(child) {
                return Some(format!(
                    "Step `{step}`: no workflow named `{child}` is in the workflows folder."
                ));
            }
            let path = call_path(&calls, child, name)?;
            Some(format!(
                "Step `{step}`: the workflow would run itself ({name} → {}).",
                path.join(" → ")
            ))
        });
        if let Some(problem) = problem
            && let Some(entry) = loaded.get_mut(name)
        {
            entry.result = Err(problem);
        }
    }
}

/// The workflows a chain of `workflow` steps goes through from `from` to
/// `to`, both included.
fn call_path(
    calls: &BTreeMap<String, Vec<(String, String)>>,
    from: &str,
    to: &str,
) -> Option<Vec<String>> {
    let mut seen = HashSet::from([from.to_owned()]);
    let mut paths = VecDeque::from([vec![from.to_owned()]]);
    while let Some(path) = paths.pop_front() {
        let last = path.last()?;
        if last == to {
            return Some(path);
        }
        for (_, child) in calls.get(last).into_iter().flatten() {
            if seen.insert(child.clone()) {
                let mut longer = path.clone();
                longer.push(child.clone());
                paths.push_back(longer);
            }
        }
    }
    None
}

#[cfg(test)]
impl WorkflowService {
    /// Opens a service over an in-memory store (tests).
    pub async fn for_tests(
        data_dir: &Path,
        agents: Arc<dyn AgentHost>,
        clock: Arc<dyn Clock>,
    ) -> Self {
        let store = Store::in_memory().await.expect("in-memory store");
        Self::with_store(data_dir, store, agents, clock)
            .await
            .expect("open")
    }

    /// Simulates a daemon restart for tests: every driver is dropped without
    /// recording anything, as a stop would.
    pub fn drop_drivers_for_tests(&self) {
        let drivers: Vec<Driver> = lock(&self.inner.drivers).drain().map(|(_, d)| d).collect();
        for mut driver in drivers {
            if let Some(task) = driver.task.take() {
                task.abort();
            }
            driver.shell_cancel.store(true, Ordering::SeqCst);
        }
    }

    /// Reopens over the same store, as a restarted daemon would (tests).
    pub async fn restarted_for_tests(&self, data_dir: &Path) -> Self {
        self.restarted_with_agents_for_tests(data_dir, Arc::clone(&self.inner.agents))
            .await
    }

    /// [`Self::restarted_for_tests`] over a restarted thread manager (tests).
    pub async fn restarted_with_agents_for_tests(
        &self,
        data_dir: &Path,
        agents: Arc<dyn AgentHost>,
    ) -> Self {
        self.drop_drivers_for_tests();
        Self::with_store(
            data_dir,
            self.inner.store.clone(),
            agents,
            Arc::clone(&self.inner.clock),
        )
        .await
        .expect("reopen")
    }

    /// [`Self::restarted_for_tests`] reading another clock, as a daemon that
    /// opens later would (tests).
    pub async fn restarted_with_clock_for_tests(
        &self,
        data_dir: &Path,
        clock: Arc<dyn Clock>,
    ) -> Self {
        self.drop_drivers_for_tests();
        Self::with_store(
            data_dir,
            self.inner.store.clone(),
            Arc::clone(&self.inner.agents),
            clock,
        )
        .await
        .expect("reopen")
    }

    /// The store's trigger row (tests).
    pub(crate) async fn trigger_for_tests(&self, workflow: &str) -> TriggerRow {
        self.inner.store.trigger(workflow).await.expect("trigger")
    }

    /// Replaces a trigger row (tests).
    pub(crate) async fn set_trigger_for_tests(&self, workflow: &str, trigger: TriggerRow) {
        self.inner
            .store
            .set_trigger(workflow, &trigger)
            .await
            .expect("set trigger");
    }

    /// Whether the definitions changed on disk since the last read (tests).
    pub async fn rescan_for_tests(&self) {
        self.rescan().await;
    }

    /// How many times the folder was read (tests).
    pub fn rescans_for_tests(&self) -> u64 {
        self.inner.rescans.load(Ordering::Relaxed)
    }

    /// The store (tests).
    pub(crate) fn store_for_tests(&self) -> &Store {
        &self.inner.store
    }
}
