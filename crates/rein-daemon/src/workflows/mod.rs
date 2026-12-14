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
use std::sync::atomic::{AtomicBool, Ordering};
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
use store::{AnswerError, RunRow, StepOutcome, StepRow, Store};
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
    cancel: watch::Sender<bool>,
    wake: Arc<Notify>,
    shell_cancel: Arc<AtomicBool>,
    task: Option<JoinHandle<()>>,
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
                runner: Mutex::default(),
                watcher: Mutex::default(),
                deliveries: Mutex::default(),
            }),
        };
        service.rescan().await;
        Ok(service)
    }

    /// Starts the runner, the folder watcher and every run that was active.
    pub fn start(&self) {
        let weak = Arc::downgrade(&self.inner);
        let watcher = notify::recommended_watcher(move |result: notify::Result<notify::Event>| {
            if result.is_err() {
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
            driver.shell_cancel.store(true, Ordering::Relaxed);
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

    /// Re-reads the folder. Emits a change when any file differs.
    async fn rescan(&self) {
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
                    next_run_at: None,
                    webhook: false,
                    concurrency: 0,
                    active_runs: active,
                    queued_runs: queued,
                }),
                Ok(definition) => {
                    let (schedule, next_run_at) = match &definition.trigger.schedule {
                        None => (None, None),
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
            WorkflowTrigger::Manual,
            false,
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

    async fn create_run(
        &self,
        definition: &Definition,
        source: String,
        payload: Value,
        trigger: WorkflowTrigger,
        untrusted: bool,
    ) -> Result<WorkflowRunSummary> {
        self.require_on()?;
        let now = self.now();
        let run = {
            let _admission = self.inner.admit.lock().await;
            let (active, queued) = self.inner.store.counts(&definition.name).await?;
            let status = if active < definition.concurrency {
                WorkflowRunStatus::Running
            } else if queued < MAX_QUEUED_RUNS {
                WorkflowRunStatus::Queued
            } else {
                return Err(WorkflowError::Conflict(format!(
                    "{queued} runs of {} are already waiting for a free slot. Try again when one finishes.",
                    definition.title
                )));
            };
            let run = RunRow {
                run_id: WorkflowRunId::generate(),
                workflow: definition.name.clone(),
                version: definition.version,
                title: definition.title.clone(),
                definition: source,
                trigger,
                payload: payload.to_string(),
                untrusted,
                status,
                step_index: 0,
                detail: None,
                created_at: now,
                updated_at: now,
                finished_at: None,
            };
            self.inner.store.insert_run(&run).await?;
            if status == WorkflowRunStatus::Running {
                self.spawn_driver(run.run_id.clone());
            }
            run
        };
        self.emit(
            WorkflowChangeReason::Run,
            Some(&run.workflow),
            Some(&run.run_id),
            None,
        );
        self.summary(&run).await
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
        let wake = lock(&self.inner.drivers)
            .get(run_id)
            .map(|driver| Arc::clone(&driver.wake));
        match wake {
            Some(wake) => wake.notify_one(),
            None => self.spawn_driver(run_id.clone()),
        }
        let workflow = self.inner.store.run(run_id).await?.map(|run| run.workflow);
        self.emit(
            WorkflowChangeReason::Run,
            workflow.as_deref(),
            Some(run_id),
            None,
        );
        Ok(())
    }

    /// Cancels a run, ending its command or stopping its agent turn.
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
            shell_cancel.store(true, Ordering::Relaxed);
            let _ = cancel.send(true);
            wake.notify_one();
        } else if let Some(step) = self.inner.store.step(run_id, run.step_index).await?
            && let Some(thread_id) = step.thread_id
            && step.kind == Some(rein_protocol::WorkflowStepKind::Agent)
        {
            // A held run (workflows off) has no driver; its agent turn may
            // still be going.
            self.inner.agents.stop(&ThreadId::new(thread_id)).await;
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

    /// Runs a failed run's failed step again.
    pub async fn retry(&self, run_id: &WorkflowRunId) -> Result<()> {
        self.require_on()?;
        let run = self.inner.store.run(run_id).await?.ok_or_else(|| {
            WorkflowError::NotFound(format!(
                "No workflow run `{run_id}` exists on this computer."
            ))
        })?;
        if !self.inner.store.retry(run_id, self.now()).await? {
            return Err(WorkflowError::Conflict(
                "Only a failed run can be retried.".into(),
            ));
        }
        self.emit(
            WorkflowChangeReason::Run,
            Some(&run.workflow),
            Some(run_id),
            None,
        );
        self.pump(&run.workflow).await;
        Ok(())
    }

    // ------------------------------------------------------------------
    // Drivers and admission
    // ------------------------------------------------------------------

    /// Starts every held or interrupted run's driver and fills free slots.
    async fn resume_all(&self) {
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
                    self.spawn_driver(run.run_id);
                }
                _ => {}
            }
            workflows.insert(run.workflow);
        }
        for workflow in workflows {
            self.pump(&workflow).await;
        }
    }

    fn spawn_driver(&self, run_id: WorkflowRunId) {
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
                let workflow = service.drive(&run_id, cancel_rx, wake, shell_cancel).await;
                {
                    let mut drivers = lock(&service.inner.drivers);
                    if drivers
                        .get(&run_id)
                        .is_some_and(|driver| driver.generation == generation)
                    {
                        drivers.remove(&run_id);
                    }
                }
                let Some(workflow) = workflow else {
                    return;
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
                    service.spawn_driver(run_id);
                }
            })
        };
        drivers.insert(
            run_id,
            Driver {
                generation,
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

    /// Admits queued runs while the workflow has free slots.
    async fn pump(&self, workflow: &str) {
        if !self.enabled() || self.closed() {
            return;
        }
        let _admission = self.inner.admit.lock().await;
        let limit = self.concurrency_of(workflow);
        loop {
            let Ok((active, _)) = self.inner.store.counts(workflow).await else {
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
                    self.spawn_driver(next.run_id.clone());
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

    /// Records a step's end and where the run goes. Returns false when the
    /// run is no longer active.
    async fn finish_step(&self, run: &RunRow, step: &StepRow, outcome: StepOutcome) -> bool {
        let terminal = outcome.run_status.is_terminal();
        match self
            .inner
            .store
            .step_finished(&run.run_id, step, &outcome, self.now())
            .await
        {
            Ok(true) => {
                self.emit(
                    WorkflowChangeReason::Run,
                    Some(&run.workflow),
                    Some(&run.run_id),
                    None,
                );
                !terminal
            }
            Ok(false) => false,
            Err(error) => {
                tracing::warn!(%error, run = %run.run_id, "could not checkpoint a workflow step");
                false
            }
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

    /// Runs one run's steps until it ends, waits forever, is cancelled or
    /// workflows are turned off. Returns the workflow name when the run
    /// ended, so its slot can be handed on.
    async fn drive(
        &self,
        run_id: &WorkflowRunId,
        cancel: watch::Receiver<bool>,
        wake: Arc<Notify>,
        shell_cancel: Arc<AtomicBool>,
    ) -> Option<String> {
        let mut workflow = None;
        loop {
            if self.closed() || !self.enabled() {
                return None;
            }
            let run = match self.inner.store.run(run_id).await {
                Ok(Some(run)) => run,
                Ok(None) => return workflow,
                Err(error) => {
                    tracing::warn!(%error, run = %run_id, "could not read a workflow run");
                    return None;
                }
            };
            workflow = Some(run.workflow.clone());
            if run.status.is_terminal() {
                return workflow;
            }
            if run.status == WorkflowRunStatus::Queued {
                return None;
            }
            let definition = match definition::parse(&run.workflow, &run.definition) {
                Ok(definition) => definition,
                Err(error) => {
                    let _ = self
                        .inner
                        .store
                        .finish(
                            run_id,
                            WorkflowRunStatus::Failed,
                            Some(format!(
                                "The definition this run started with cannot be read: {error}"
                            )),
                            self.now(),
                        )
                        .await;
                    self.emit(
                        WorkflowChangeReason::Run,
                        Some(&run.workflow),
                        Some(run_id),
                        None,
                    );
                    return workflow;
                }
            };
            let index = run.step_index;
            let Some(step) = definition.steps.get(index) else {
                let _ = self
                    .inner
                    .store
                    .finish(run_id, WorkflowRunStatus::Succeeded, None, self.now())
                    .await;
                self.emit(
                    WorkflowChangeReason::Run,
                    Some(&run.workflow),
                    Some(run_id),
                    None,
                );
                return workflow;
            };
            let rows = match self.inner.store.steps(run_id).await {
                Ok(rows) => rows,
                Err(error) => {
                    tracing::warn!(%error, run = %run_id, "could not read workflow steps");
                    return None;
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
                        if !self.finish_step(&run, &row, outcome).await {
                            return workflow;
                        }
                        continue;
                    }
                    Err(error) => {
                        self.finish_step(&run, &row, Self::failed(step, error, None, None, index))
                            .await;
                        return workflow;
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
                    self.finish_step(&run, &row, outcome).await;
                    return workflow;
                }
                Action::Shell(shell) => {
                    if existing.as_ref().and_then(|row| row.status)
                        == Some(WorkflowStepStatus::Running)
                    {
                        // The daemon stopped while this command ran.
                        let _ = self
                            .inner
                            .store
                            .interrupt(
                                run_id,
                                index,
                                "The daemon stopped while this command ran, so whether it finished is unknown. Retry runs it again.",
                                self.now(),
                            )
                            .await;
                        self.emit(
                            WorkflowChangeReason::Run,
                            Some(&run.workflow),
                            Some(run_id),
                            None,
                        );
                        return workflow;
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
                        self.finish_step(&run, &row, Self::failed(step, error, None, None, index))
                            .await;
                        return workflow;
                    }
                    env.insert("REIN_WORKFLOW".into(), run.workflow.clone());
                    env.insert("REIN_RUN_ID".into(), run.run_id.0.clone());
                    env.insert("REIN_STEP".into(), step.id.clone());
                    row.status = Some(WorkflowStepStatus::Running);
                    row.started_at = Some(self.now());
                    match self
                        .inner
                        .store
                        .step_started(run_id, &row, self.now())
                        .await
                    {
                        Ok(true) => {}
                        Ok(false) => return workflow,
                        Err(error) => {
                            tracing::warn!(%error, "could not checkpoint a workflow step");
                            return None;
                        }
                    }
                    self.emit(
                        WorkflowChangeReason::Run,
                        Some(&run.workflow),
                        Some(run_id),
                        None,
                    );
                    shell_cancel.store(false, Ordering::Relaxed);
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
                        shell::ShellEnd::Cancelled => return workflow,
                        shell::ShellEnd::Failed(error) => {
                            Self::failed(step, error, None, None, index)
                        }
                    };
                    if !self.finish_step(&run, &row, outcome).await {
                        return workflow;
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
                            match self
                                .inner
                                .store
                                .step_started(run_id, &row, self.now())
                                .await
                            {
                                Ok(true) => {}
                                Ok(false) => return workflow,
                                Err(error) => {
                                    tracing::warn!(%error, "could not checkpoint a workflow step");
                                    return None;
                                }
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
                    if !self.inner.agents.exists(&thread_id).await {
                        let started = match context.render(&agent.prompt, Mode::Prompt) {
                            Ok(prompt) => self.inner.agents.start(&thread_id, agent, prompt).await,
                            Err(error) => Err(format!("`prompt`: {error}")),
                        };
                        if let Err(error) = started {
                            self.finish_step(
                                &run,
                                &row,
                                Self::failed(step, error, None, None, index),
                            )
                            .await;
                            return workflow;
                        }
                    }
                    let outcome = match self
                        .inner
                        .agents
                        .wait(&thread_id, cancel.clone(), agent.timeout)
                        .await
                    {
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
                        AgentEnd::Cancelled => return workflow,
                        AgentEnd::Detached => return None,
                    };
                    if !self.finish_step(&run, &row, outcome).await {
                        return workflow;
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
                                self.finish_step(
                                    &run,
                                    &row,
                                    Self::failed(step, error, None, None, index),
                                )
                                .await;
                                return workflow;
                            }
                        };
                        row.status = Some(WorkflowStepStatus::Waiting);
                        row.ask_title = Some(title);
                        row.ask_body = body;
                        row.ask_choices = ask.choices.clone();
                        row.started_at = Some(self.now());
                        match self
                            .inner
                            .store
                            .step_started(run_id, &row, self.now())
                            .await
                        {
                            Ok(true) => {}
                            Ok(false) => return workflow,
                            Err(error) => {
                                tracing::warn!(%error, "could not checkpoint a workflow question");
                                return None;
                            }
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
                                    return None;
                                }
                            }
                        }
                        match self.inner.store.run(run_id).await {
                            Ok(Some(current))
                                if current.status == WorkflowRunStatus::Waiting
                                    && current.step_index == index =>
                            {
                                if self.closed() {
                                    return None;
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
            let Ok(mut trigger) = self.inner.store.trigger(&definition.name).await else {
                continue;
            };
            let mut fire = false;
            if trigger.schedule_key.as_deref() != Some(&key) || trigger.next_at.is_none() {
                if trigger.schedule_key.as_deref() != Some(&key) {
                    trigger.anchor = Some(now);
                }
                trigger.schedule_key = Some(key);
            } else if let Some(next_at) = trigger.next_at
                && next_at <= now
            {
                fire = now - next_at <= chrono::Duration::minutes(MISSED_SLOT_GRACE_MINUTES);
                if !fire {
                    tracing::info!(workflow = %definition.name, slot = %next_at, "skipping a scheduled workflow slot missed by more than ten minutes");
                }
            } else {
                soonest = min_time(soonest, trigger.next_at);
                continue;
            }
            if fire {
                let mut payload = Self::defaults(&definition);
                payload.retain(|_, value| !value.is_null());
                if let Err(error) = self
                    .create_run(
                        &definition,
                        source,
                        Value::Object(payload),
                        WorkflowTrigger::Schedule,
                        false,
                    )
                    .await
                {
                    tracing::warn!(%error, workflow = %definition.name, "a scheduled workflow run did not start");
                }
            }
            let anchor = trigger.anchor.unwrap_or(now);
            trigger.next_at = crate::schedules::next_after(spec, zone, anchor, now)
                .ok()
                .flatten();
            if let Err(error) = self
                .inner
                .store
                .set_trigger(&definition.name, &trigger)
                .await
            {
                tracing::warn!(%error, "could not save a workflow's next slot");
            }
            soonest = min_time(soonest, trigger.next_at);
        }
        soonest
    }

    async fn webhook_secret(&self, workflow: &str, rotate: bool) -> Result<String> {
        let mut trigger = self.inner.store.trigger(workflow).await?;
        if let Some(secret) = trigger.webhook_secret.as_ref().filter(|_| !rotate) {
            return Ok(secret.clone());
        }
        let secret = crate::auth::generate_token();
        trigger.webhook_secret = Some(secret.clone());
        self.inner.store.set_trigger(workflow, &trigger).await?;
        Ok(secret)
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
            WorkflowTrigger::Webhook,
            true,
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
            driver.shell_cancel.store(true, Ordering::Relaxed);
        }
    }

    /// Reopens over the same store, as a restarted daemon would (tests).
    pub async fn restarted_for_tests(&self, data_dir: &Path) -> Self {
        self.drop_drivers_for_tests();
        Self::with_store(
            data_dir,
            self.inner.store.clone(),
            Arc::clone(&self.inner.agents),
            Arc::clone(&self.inner.clock),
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
}
