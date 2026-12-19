//! Durable multi-stage workflows (ADR-152).
//!
//! A workflow is a TOML file in `<data dir>/workflows/` that chains `agent`,
//! `shell`, `ask` and `stop` steps, each optionally guarded by an `if`. The
//! daemon watches the folder and reloads a file as soon as it changes; a file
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
//!   twice by itself. **Retry** runs it again.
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
//! by name with a payload; a webhook supplies a payload. Payload values reach
//! a shell step only as environment variables or standard input, never as
//! command text, and reach an agent prompt wrapped as untrusted data when a
//! webhook sent them.

mod agent;
pub mod cli;
mod definition;
mod settings;
mod shell;
mod store;
mod template;
#[cfg(test)]
mod tests;

pub use agent::{AgentEnd, AgentHost, ManagerAgentHost};
pub use definition::{Definition, parse as parse_definition};
pub use settings::WorkflowSettingsStore;
pub use store::DB_FILE;

use std::collections::{BTreeMap, HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use chrono::{DateTime, Utc};
use rein_protocol::{
    ProtoError, ProtoErrorCode, ThreadId, WorkflowAsk, WorkflowChangeReason, WorkflowDefinition,
    WorkflowRunDetail, WorkflowRunId, WorkflowRunStatus, WorkflowRunSummary, WorkflowSettings,
    WorkflowSettingsView, WorkflowStepRun, WorkflowStepStatus, WorkflowTrigger,
};
use serde_json::Value;
use tokio::sync::{Mutex as AsyncMutex, Notify, broadcast, watch};
use tokio::task::JoinHandle;

use crate::threads::Clock;

use definition::{Action, ConditionOp};
#[cfg(test)]
use store::TriggerRow;
use store::{AnswerError, PendingStop, RunRow, ScheduleSlot, StepOutcome, StepRow, Store};
use template::{Context, Mode, StepValues};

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
        (step.status == Some(WorkflowStepStatus::Waiting)).then(|| WorkflowAsk {
            run_id: run.run_id.clone(),
            workflow: run.workflow.clone(),
            workflow_title: run.title.clone(),
            step_id: step.step_id.clone(),
            title: step.ask_title.clone().unwrap_or_default(),
            body: step.ask_body.clone(),
            choices: step.ask_choices.clone(),
            asked_at: step.started_at.unwrap_or(run.updated_at),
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
        })
    }

    /// Recent runs, newest first, plus every active run.
    pub async fn runs(
        &self,
        workflow: Option<&str>,
        limit: Option<u32>,
    ) -> Result<Vec<WorkflowRunSummary>> {
        let limit = limit
            .unwrap_or(50)
            .clamp(1, rein_protocol::WORKFLOW_RUNS_PAGE_MAX);
        let rows = self.inner.store.runs(workflow, limit).await?;
        let mut out = Vec::with_capacity(rows.len());
        for row in &rows {
            out.push(self.summary(row).await?);
        }
        Ok(out)
    }

    /// One run with every step, including the ones not reached.
    pub async fn run(&self, run_id: &WorkflowRunId) -> Result<WorkflowRunDetail> {
        let run = self.inner.store.run(run_id).await?.ok_or_else(|| {
            WorkflowError::NotFound(format!(
                "No workflow run `{run_id}` exists on this computer."
            ))
        })?;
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
                    thread_id: row.and_then(|row| row.thread_id.clone()).map(ThreadId::new),
                    error: row.and_then(|row| row.error.clone()),
                    started_at: row.and_then(|row| row.started_at),
                    finished_at: row.and_then(|row| row.finished_at),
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

    /// Starts a run from the start form or the CLI.
    pub async fn start_run(
        &self,
        workflow: &str,
        values: BTreeMap<String, String>,
    ) -> Result<WorkflowRunSummary> {
        self.require_on()?;
        self.rescan().await;
        let (definition, source) = self.usable(workflow)?;
        let mut payload = serde_json::Map::new();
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
        self.create_run(
            &definition,
            source,
            Value::Object(payload),
            StartOptions {
                trigger: WorkflowTrigger::Manual,
                untrusted: false,
                slot: None,
                webhook_secret: None,
            },
        )
        .await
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

    fn defaults(definition: &Definition) -> serde_json::Map<String, Value> {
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
        let now = self.now();
        let mut run = RunRow {
            run_id: WorkflowRunId::generate(),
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
        };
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
            let (_, queued) = self.slots(&definition.name).await?;
            let free = definition
                .concurrency
                .saturating_sub(self.active_count(&definition.name).await?);
            let refused = (queued >= free.saturating_add(MAX_QUEUED_RUNS)).then(|| {
                format!(
                    "{queued} runs of {} are already waiting for a free slot. Try again when one finishes.",
                    definition.title
                )
            });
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
                    run.finished_at = Some(now);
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
        let workflow = self.inner.store.run(run_id).await?.map(|run| run.workflow);
        let wake = lock(&self.inner.drivers)
            .get(run_id)
            .map(|driver| Arc::clone(&driver.wake));
        match (wake, &workflow) {
            (Some(wake), _) => wake.notify_one(),
            (None, Some(workflow)) => self.spawn_driver(run_id.clone(), workflow.clone()),
            (None, None) => {}
        }
        self.emit(
            WorkflowChangeReason::Run,
            workflow.as_deref(),
            Some(run_id),
            None,
        );
        Ok(())
    }

    /// Cancels a run, ending its command or stopping its agent turn.
    ///
    /// The run is cancelled at once, but its slot stays taken until its
    /// driver has ended the command or the turn: the next run never starts
    /// beside a command that is still writing.
    pub async fn cancel(&self, run_id: &WorkflowRunId) -> Result<()> {
        let run = self.inner.store.run(run_id).await?.ok_or_else(|| {
            WorkflowError::NotFound(format!(
                "No workflow run `{run_id}` exists on this computer."
            ))
        })?;
        if self.inner.store.cancel(run_id, self.now()).await?.is_none() {
            return Err(WorkflowError::Conflict(
                "This run has already ended.".into(),
            ));
        }
        let driver = lock(&self.inner.drivers).get(run_id).map(|driver| {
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
        } else if let Some(step) = self.inner.store.step(run_id, run.step_index).await?
            && let Some(thread_id) = step.thread_id
            && step.kind == Some(rein_protocol::WorkflowStepKind::Agent)
        {
            // A held run (workflows off) has no driver; its agent turn may
            // still be going.
            if let Err(error) = self.inner.agents.stop(&ThreadId::new(thread_id)).await {
                tracing::warn!(%error, run = %run_id, "could not stop a held workflow run's agent turn");
            }
        }
        self.emit(
            WorkflowChangeReason::Run,
            Some(&run.workflow),
            Some(run_id),
            None,
        );
        self.prune_and_pump(&run.workflow).await;
        Ok(())
    }

    /// Runs a failed run's failed step again, through the same queue as a
    /// new start and within the same cap.
    pub async fn retry(&self, run_id: &WorkflowRunId) -> Result<()> {
        self.require_on()?;
        let run = self.inner.store.run(run_id).await?.ok_or_else(|| {
            WorkflowError::NotFound(format!(
                "No workflow run `{run_id}` exists on this computer."
            ))
        })?;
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
            let thread_id = ThreadId::new(stop.thread_id);
            if !self.inner.agents.exists(&thread_id).await {
                continue;
            }
            if let Err(error) = self.inner.agents.forget_restart(&thread_id).await {
                tracing::warn!(%error, run = %stop.run_id, "a cancelled workflow turn may be continued after the restart");
            }
            if let Err(error) = self.inner.agents.stop(&thread_id).await {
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
        self.inner
            .agents
            .hold_resumes(&ThreadId::new(stop.thread_id.clone()));
        let generation = self.inner.generations.fetch_add(1, Ordering::Relaxed);
        let (cancel, cancel_rx) = watch::channel(false);
        let service = self.clone();
        let task = {
            let stop = stop.clone();
            tokio::spawn(async move {
                let thread_id = ThreadId::new(stop.thread_id.clone());
                let agents = &service.inner.agents;
                let settled = if agents.exists(&thread_id).await {
                    // Forgotten before the stop is cleared, so the daemon's
                    // continuation never finds the mark once the slot is free.
                    if let Err(error) = agents.forget_restart(&thread_id).await {
                        tracing::warn!(%error, run = %stop.run_id, "a cancelled workflow turn may be continued after the restart");
                    }
                    service
                        .halt_agent(&stop.run_id, &stop.workflow, &thread_id, &cancel_rx)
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
                    agents.release_resumes(&thread_id);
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
                        thread: row.thread_id.clone(),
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
        thread_id: &ThreadId,
        cancel: &watch::Receiver<bool>,
    ) -> bool {
        let mut cancel = cancel.clone();
        let mut noted = false;
        // No resume continues the turn while it is being stopped, even one a
        // resync retry restores; the stop cancels it instead (ADR-152).
        self.inner.agents.hold_resumes(thread_id);
        loop {
            let stopped = self.inner.agents.stop(thread_id).await;
            match self
                .inner
                .agents
                .settle(thread_id, &mut cancel, STOP_PATIENCE)
                .await
            {
                None => return false,
                Some(true) => {
                    self.inner.agents.release_resumes(thread_id);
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
                    let outcome = match end {
                        shell::ShellEnd::Exited { code, output } => {
                            if code == 0 || shell.continue_on_error {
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
                    match self.finish_step(&run, &row, outcome).await {
                        Some(true) => {}
                        Some(false) => return ended,
                        None => return DriveEnd::Stranded,
                    }
                }
                Action::Agent(agent) => {
                    let thread_id = match existing.as_ref().and_then(|row| row.thread_id.clone()) {
                        Some(thread_id) => ThreadId::new(thread_id),
                        None => {
                            let thread_id = ThreadId::new_uuid_v7();
                            row.thread_id = Some(thread_id.as_str().to_owned());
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
                            thread_id
                        }
                    };
                    row.thread_id = Some(thread_id.as_str().to_owned());
                    if Self::cancelled(&cancel, &shell_cancel) {
                        // A resumed step's thread may already be working.
                        if self.inner.agents.exists(&thread_id).await
                            && !self
                                .halt_agent(run_id, &run.workflow, &thread_id, &cancel)
                                .await
                        {
                            return DriveEnd::Held;
                        }
                        return ended;
                    }
                    if !self.inner.agents.exists(&thread_id).await {
                        let started = match context.render(&agent.prompt, Mode::Prompt) {
                            Ok(prompt) => self.inner.agents.start(&thread_id, agent, prompt).await,
                            Err(error) => Err(format!("`prompt`: {error}")),
                        };
                        if let Err(error) = started {
                            return self
                                .finish_and_end(
                                    &run,
                                    &row,
                                    Self::failed(step, error, None, None, index),
                                )
                                .await;
                        }
                    }
                    // The limit counts from the step's durable start, so a
                    // restart (an update, say) never gives a resumed step its
                    // full time again; the time the daemon was down counts.
                    let remaining = remaining_time(agent.timeout, row.started_at, self.now());
                    let end = self
                        .inner
                        .agents
                        .wait(&thread_id, cancel.clone(), remaining)
                        .await;
                    if matches!(end, AgentEnd::TimedOut | AgentEnd::Cancelled)
                        && !self
                            .halt_agent(run_id, &run.workflow, &thread_id, &cancel)
                            .await
                    {
                        return DriveEnd::Held;
                    }
                    let outcome = match end {
                        AgentEnd::Replied(reply) => Self::succeeded(Some(reply), None, index),
                        AgentEnd::Failed(error) => Self::failed(step, error, None, None, index),
                        AgentEnd::TimedOut => Self::failed(
                            step,
                            format!(
                                "The agent ran longer than its {} limit and its turn was stopped.",
                                describe_duration(agent.timeout)
                            ),
                            None,
                            None,
                            index,
                        ),
                        AgentEnd::Cancelled => return ended,
                        AgentEnd::Detached => return DriveEnd::Held,
                    };
                    match self.finish_step(&run, &row, outcome).await {
                        Some(true) => {}
                        Some(false) => return ended,
                        None => return DriveEnd::Stranded,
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
                        let started = self
                            .durably("question", || {
                                self.inner.store.step_started(run_id, &row, self.now())
                            })
                            .await;
                        match started {
                            Some(true) => {}
                            Some(false) => return ended,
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
                    let mut cancel = cancel.clone();
                    loop {
                        tokio::select! {
                            _ = wake.notified() => {}
                            changed = cancel.changed() => {
                                if changed.is_err() {
                                    return DriveEnd::Held;
                                }
                            }
                        }
                        match self.inner.store.run(run_id).await {
                            Ok(Some(current))
                                if current.status == WorkflowRunStatus::Waiting
                                    && current.step_index == index =>
                            {
                                if self.closed() {
                                    return DriveEnd::Held;
                                }
                            }
                            _ => break,
                        }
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
                        trigger: WorkflowTrigger::Schedule,
                        untrusted: false,
                        slot: Some(slot.clone()),
                        webhook_secret: None,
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
                trigger: WorkflowTrigger::Webhook,
                untrusted: true,
                slot: None,
                webhook_secret: Some(secret),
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
    out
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
