//! `workflows.db`: runs, step checkpoints and trigger state.
//!
//! Its own SQLite file beside the journal, like memory's, so a long run's
//! writes never wait on thread writes and the feature can be removed by
//! deleting one file. Every write that moves a run is conditional on the run
//! still being active, inside one transaction: a cancel that lands while a
//! step finishes wins, and the step's late result is dropped instead of
//! reviving the run.
//!
//! Every write goes through one writer connection, and every transaction that
//! reads before it writes opens with `BEGIN IMMEDIATE`, so it holds the write
//! lock from its first read. Two writers never race for the lock half way
//! through (`SQLITE_BUSY_SNAPSHOT`, which a busy timeout does not retry);
//! they queue instead. Reads use their own connections and never wait.
//!
//! A child run is stored in the same transaction as the `workflow` step that
//! waits for it, and a signal in the same transaction that moves its waiting
//! step on, so a restart finds both or neither.

mod forge_events;

use std::path::Path;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use rein_protocol::{
    WorkflowAsk, WorkflowRunId, WorkflowRunParent, WorkflowRunStatus, WorkflowRunSummary,
    WorkflowSignalField, WorkflowSignalWait, WorkflowStepKind, WorkflowStepStatus, WorkflowTrigger,
};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePool, SqlitePoolOptions, SqliteRow};
use sqlx::{Row, Sqlite, Transaction};

/// The database file in the data directory.
pub const DB_FILE: &str = "workflows.db";

const SCHEMA: &str = r#"
CREATE TABLE IF NOT EXISTS workflow_runs (
    run_id TEXT PRIMARY KEY,
    workflow TEXT NOT NULL,
    version INTEGER NOT NULL,
    title TEXT NOT NULL,
    definition TEXT NOT NULL,
    trigger TEXT NOT NULL,
    payload TEXT NOT NULL,
    untrusted INTEGER NOT NULL,
    status TEXT NOT NULL,
    step_index INTEGER NOT NULL,
    detail TEXT,
    created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    finished_at TEXT,
    queued_at TEXT,
    subject TEXT,
    tags TEXT,
    parent_run_id TEXT,
    parent_step_id TEXT,
    parent_step_index INTEGER,
    idempotency_key TEXT
);
CREATE INDEX IF NOT EXISTS workflow_runs_by_workflow ON workflow_runs (workflow, created_at);
CREATE INDEX IF NOT EXISTS workflow_runs_by_status ON workflow_runs (status);
CREATE TABLE IF NOT EXISTS workflow_steps (
    run_id TEXT NOT NULL REFERENCES workflow_runs (run_id) ON DELETE CASCADE,
    step_index INTEGER NOT NULL,
    step_id TEXT NOT NULL,
    kind TEXT NOT NULL,
    status TEXT NOT NULL,
    output TEXT,
    exit_code INTEGER,
    thread_id TEXT,
    choice TEXT,
    error TEXT,
    ask_title TEXT,
    ask_body TEXT,
    ask_choices TEXT,
    started_at TEXT,
    finished_at TEXT,
    attempt INTEGER,
    wake_at TEXT,
    child_run_id TEXT,
    signal TEXT,
    work TEXT,
    PRIMARY KEY (run_id, step_index)
);
CREATE TABLE IF NOT EXISTS workflow_triggers (
    workflow TEXT PRIMARY KEY,
    webhook_secret TEXT,
    schedule_key TEXT,
    anchor TEXT,
    next_at TEXT
);
CREATE TABLE IF NOT EXISTS workflow_stops (
    run_id TEXT PRIMARY KEY,
    workflow TEXT NOT NULL,
    thread_id TEXT NOT NULL,
    work TEXT
);
CREATE TABLE IF NOT EXISTS workflow_signals (
    seq INTEGER PRIMARY KEY AUTOINCREMENT,
    run_id TEXT NOT NULL REFERENCES workflow_runs (run_id) ON DELETE CASCADE,
    signal_id TEXT NOT NULL,
    name TEXT NOT NULL,
    payload TEXT NOT NULL,
    untrusted INTEGER NOT NULL,
    received_at TEXT NOT NULL,
    taken_at TEXT,
    UNIQUE (run_id, signal_id)
);
CREATE TABLE IF NOT EXISTS workflow_values (
    workflow TEXT NOT NULL,
    key TEXT NOT NULL,
    value TEXT NOT NULL,
    updated_at TEXT NOT NULL,
    PRIMARY KEY (workflow, key)
);
"#;

/// Columns added since the tables were first released, as (table, column,
/// type). All may be empty: a run or step from before them reads as one
/// without the feature.
const ADDED_COLUMNS: &[(&str, &str, &str)] = &[
    ("workflow_runs", "queued_at", "TEXT"),
    ("workflow_runs", "subject", "TEXT"),
    ("workflow_runs", "tags", "TEXT"),
    ("workflow_runs", "parent_run_id", "TEXT"),
    ("workflow_runs", "parent_step_id", "TEXT"),
    ("workflow_runs", "parent_step_index", "INTEGER"),
    ("workflow_runs", "idempotency_key", "TEXT"),
    ("workflow_steps", "attempt", "INTEGER"),
    ("workflow_steps", "wake_at", "TEXT"),
    ("workflow_steps", "child_run_id", "TEXT"),
    ("workflow_steps", "signal", "TEXT"),
    ("workflow_steps", "work", "TEXT"),
    ("workflow_stops", "work", "TEXT"),
];

/// Indexes on added columns, made once every column is there.
const ADDED_INDEXES: &str = r#"
CREATE INDEX IF NOT EXISTS workflow_runs_by_parent ON workflow_runs (parent_run_id);
CREATE INDEX IF NOT EXISTS workflow_runs_by_subject ON workflow_runs (subject);
CREATE UNIQUE INDEX IF NOT EXISTS workflow_runs_by_key ON workflow_runs (workflow, idempotency_key)
    WHERE idempotency_key IS NOT NULL;
"#;

const ACTIVE: &str = "('queued', 'running', 'waiting')";
/// The columns a run is read from. Reads name them rather than `*`: SQLite
/// re-prepares a statement whose table changed after the connection read the
/// schema (an upgrade adding `queued_at` on the writer while a reader holds
/// the old schema), and a `*` that grew then has more columns than sqlx
/// counted when it prepared it, which panics its worker thread (WP66).
const RUN_COLUMNS: &str = "run_id, workflow, version, title, definition, trigger, payload, \
    untrusted, status, step_index, detail, created_at, updated_at, finished_at, subject, tags, \
    parent_run_id, parent_step_id, parent_step_index, idempotency_key";
/// The columns a step is read from, named for the same reason.
const STEP_COLUMNS: &str = "run_id, step_index, step_id, kind, status, output, exit_code, \
    thread_id, choice, error, ask_title, ask_body, ask_choices, started_at, finished_at, attempt, \
    wake_at, child_run_id, signal, work";

/// A storage failure, in words.
#[derive(Debug)]
pub struct StoreError(pub String);

impl std::fmt::Display for StoreError {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "workflows.db: {}", self.0)
    }
}

impl From<sqlx::Error> for StoreError {
    fn from(error: sqlx::Error) -> Self {
        Self(error.to_string())
    }
}

type Result<T> = std::result::Result<T, StoreError>;

/// A cancelled run's agent turn that is still being stopped. Its run is
/// terminal, but it keeps the workflow's slot until the turn has ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct PendingStop {
    /// The cancelled run.
    pub run_id: WorkflowRunId,
    /// Its workflow, whose slot the stop holds.
    pub workflow: String,
    /// The step's thread.
    pub thread_id: String,
    /// Which turn it is, as [`super::work::AgentWork`] saves it.
    pub work: Option<String>,
}

/// The run and step a child run belongs to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ParentRef {
    /// The parent run.
    pub run_id: WorkflowRunId,
    /// Its `workflow` step.
    pub step_id: String,
    /// That step's index.
    pub step_index: usize,
}

/// What a waiting `signal` step waits for.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct SignalSpec {
    /// The signal's name.
    pub name: String,
    /// Its fields.
    pub fields: Vec<WorkflowSignalField>,
}

/// One run as stored.
#[derive(Clone, Debug, PartialEq)]
pub struct RunRow {
    /// Id.
    pub run_id: WorkflowRunId,
    /// Workflow name.
    pub workflow: String,
    /// Definition version.
    pub version: u32,
    /// Title when started.
    pub title: String,
    /// The definition file's text when the run started; the run executes it.
    pub definition: String,
    /// What started it.
    pub trigger: WorkflowTrigger,
    /// JSON payload.
    pub payload: String,
    /// The payload, a signal or a child run's result came from outside.
    pub untrusted: bool,
    /// Where it is.
    pub status: WorkflowRunStatus,
    /// The next step to run (or the one running, waiting or failed).
    pub step_index: usize,
    /// Failure or stop text.
    pub detail: Option<String>,
    /// Created.
    pub created_at: DateTime<Utc>,
    /// Last change.
    pub updated_at: DateTime<Utc>,
    /// Ended.
    pub finished_at: Option<DateTime<Utc>>,
    /// What it is about.
    pub subject: Option<String>,
    /// Its tags.
    pub tags: Vec<String>,
    /// The step that started it.
    pub parent: Option<ParentRef>,
    /// The key its starter gave.
    pub idempotency_key: Option<String>,
}

/// Which runs a list holds.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct RunFilter {
    /// Only this workflow's.
    pub workflow: Option<String>,
    /// Only runs that carry every one of these.
    pub tags: Vec<String>,
    /// Only runs with exactly this subject.
    pub subject: Option<String>,
}

/// A run a cancel ended.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct CancelledRun {
    /// The run.
    pub run_id: WorkflowRunId,
    /// Its workflow.
    pub workflow: String,
    /// The step it was at.
    pub step_index: usize,
}

/// A signal to store.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct NewSignal {
    /// The sender's id, or a fresh one.
    pub signal_id: String,
    /// The signal's name.
    pub name: String,
    /// JSON payload.
    pub payload: String,
    /// The payload is not the person's own words.
    pub untrusted: bool,
}

/// Why a signal was refused.
#[derive(Debug, PartialEq)]
pub enum SignalError {
    /// The run ended, or no step left in it waits for this signal.
    NotWaiting,
    /// Every step left that waits for it already has one.
    AlreadySent,
    /// The id was used for another signal.
    IdReused,
    /// Storage failed.
    Store(String),
}

impl From<StoreError> for SignalError {
    fn from(error: StoreError) -> Self {
        Self::Store(error.0)
    }
}

impl From<sqlx::Error> for SignalError {
    fn from(error: sqlx::Error) -> Self {
        Self::Store(error.to_string())
    }
}

/// One step checkpoint.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct StepRow {
    /// Index in the definition.
    pub step_index: usize,
    /// Step id.
    pub step_id: String,
    /// Kind.
    pub kind: Option<WorkflowStepKind>,
    /// Status.
    pub status: Option<WorkflowStepStatus>,
    /// Output.
    pub output: Option<String>,
    /// Exit code.
    pub exit_code: Option<i32>,
    /// Thread id.
    pub thread_id: Option<String>,
    /// Answer.
    pub choice: Option<String>,
    /// Failure text.
    pub error: Option<String>,
    /// Rendered question.
    pub ask_title: Option<String>,
    /// Rendered context.
    pub ask_body: Option<String>,
    /// Choices.
    pub ask_choices: Vec<String>,
    /// Started.
    pub started_at: Option<DateTime<Utc>>,
    /// Ended.
    pub finished_at: Option<DateTime<Utc>>,
    /// Which attempt this is, from 1; 0 when none was recorded.
    pub attempt: u32,
    /// When it moves on by itself.
    pub wake_at: Option<DateTime<Utc>>,
    /// A `workflow` step's child run.
    pub child_run_id: Option<WorkflowRunId>,
    /// What a `signal` step waits for.
    pub signal: Option<SignalSpec>,
    /// Which turn an `agent` step owns, as [`super::work::AgentWork`] saves it.
    pub work: Option<String>,
}

/// A step's result and where the run goes next, committed together.
#[derive(Clone, Debug)]
pub struct StepOutcome {
    /// The step's final status.
    pub status: WorkflowStepStatus,
    /// Output.
    pub output: Option<String>,
    /// Exit code.
    pub exit_code: Option<i32>,
    /// Answer.
    pub choice: Option<String>,
    /// Failure text.
    pub error: Option<String>,
    /// The run's new status.
    pub run_status: WorkflowRunStatus,
    /// The run's new step index.
    pub next_index: usize,
    /// The run's detail.
    pub detail: Option<String>,
}

/// A trigger's durable state.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct TriggerRow {
    /// The webhook path secret.
    pub webhook_secret: Option<String>,
    /// The schedule and zone the next slot was computed for.
    pub schedule_key: Option<String>,
    /// The anchor `every` schedules count from.
    pub anchor: Option<DateTime<Utc>>,
    /// The next slot.
    pub next_at: Option<DateTime<Utc>>,
}

/// A schedule's next slot, saved with the run the due slot started so the
/// two can never disagree after a restart.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct ScheduleSlot {
    /// The schedule and zone the slot was computed for.
    pub key: String,
    /// The anchor `every` schedules count from.
    pub anchor: Option<DateTime<Utc>>,
    /// The next slot.
    pub next_at: Option<DateTime<Utc>>,
}

/// Why an answer was refused.
#[derive(Debug, PartialEq)]
pub enum AnswerError {
    /// No such run, or the step is not waiting.
    NotWaiting,
    /// The choice is not one of the step's.
    BadChoice(Vec<String>),
    /// Storage failed.
    Store(String),
}

fn time(value: DateTime<Utc>) -> String {
    value.to_rfc3339_opts(chrono::SecondsFormat::Micros, true)
}

fn parse_time(value: Option<String>) -> Option<DateTime<Utc>> {
    value.and_then(|value| DateTime::<Utc>::from_str(&value).ok())
}

fn run_from(row: &SqliteRow) -> Result<RunRow> {
    let status: String = row.try_get("status")?;
    let trigger: String = row.try_get("trigger")?;
    let version: i64 = row.try_get("version")?;
    let index: i64 = row.try_get("step_index")?;
    let tags: Option<String> = row.try_get("tags")?;
    let parent = match (
        row.try_get::<Option<String>, _>("parent_run_id")?,
        row.try_get::<Option<String>, _>("parent_step_id")?,
        row.try_get::<Option<i64>, _>("parent_step_index")?,
    ) {
        (Some(run_id), Some(step_id), Some(step_index)) => Some(ParentRef {
            run_id: WorkflowRunId(run_id),
            step_id,
            step_index: usize::try_from(step_index).unwrap_or(0),
        }),
        _ => None,
    };
    Ok(RunRow {
        run_id: WorkflowRunId(row.try_get("run_id")?),
        workflow: row.try_get("workflow")?,
        version: u32::try_from(version).unwrap_or(0),
        title: row.try_get("title")?,
        definition: row.try_get("definition")?,
        trigger: WorkflowTrigger::parse(&trigger).unwrap_or(WorkflowTrigger::Manual),
        payload: row.try_get("payload")?,
        untrusted: row.try_get::<i64, _>("untrusted")? != 0,
        status: WorkflowRunStatus::parse(&status)
            .ok_or_else(|| StoreError(format!("unknown run status `{status}`")))?,
        step_index: usize::try_from(index).unwrap_or(0),
        detail: row.try_get("detail")?,
        created_at: parse_time(row.try_get("created_at")?).unwrap_or_default(),
        updated_at: parse_time(row.try_get("updated_at")?).unwrap_or_default(),
        finished_at: parse_time(row.try_get("finished_at")?),
        subject: row.try_get("subject")?,
        tags: tags
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default(),
        parent,
        idempotency_key: row.try_get("idempotency_key")?,
    })
}

/// Only the columns shared by an open question and a run list. Both
/// queries join on the exact current step, even when an older ask remains.
const ASK_COLUMNS: &str = "r.run_id, r.workflow, r.title, r.updated_at,
    s.step_id, s.ask_title, s.ask_body, s.ask_choices, s.started_at, s.wake_at";

fn ask_from(row: &SqliteRow) -> Result<WorkflowAsk> {
    Ok(WorkflowAsk {
        run_id: WorkflowRunId(row.try_get("run_id")?),
        workflow: row.try_get("workflow")?,
        workflow_title: row.try_get("title")?,
        step_id: row.try_get("step_id")?,
        title: row
            .try_get::<Option<String>, _>("ask_title")?
            .unwrap_or_default(),
        body: row.try_get("ask_body")?,
        choices: row
            .try_get::<Option<String>, _>("ask_choices")?
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default(),
        asked_at: parse_time(row.try_get("started_at")?)
            .or(parse_time(row.try_get("updated_at")?))
            .unwrap_or_default(),
        expires_at: parse_time(row.try_get("wake_at")?),
    })
}

fn summary_from(row: &SqliteRow) -> Result<WorkflowRunSummary> {
    let status: String = row.try_get("status")?;
    let trigger: String = row.try_get("trigger")?;
    let updated_at = parse_time(row.try_get("updated_at")?).unwrap_or_default();
    let wake_at = parse_time(row.try_get("wake_at")?);
    let current_step: Option<String> = row.try_get("step_id")?;
    let waiting = row.try_get::<Option<&str>, _>("step_status")? == Some("waiting");
    let ask = if waiting && row.try_get::<Option<&str>, _>("kind")? == Some("ask") {
        Some(ask_from(row)?)
    } else {
        None
    };
    let signal = row
        .try_get::<Option<&str>, _>("signal")?
        .filter(|_| waiting)
        .and_then(|json| serde_json::from_str::<SignalSpec>(json).ok());
    let started = parse_time(row.try_get("started_at")?);
    let parent = match (
        row.try_get::<Option<String>, _>("parent_run_id")?,
        row.try_get::<Option<String>, _>("parent_step_id")?,
        row.try_get::<Option<i64>, _>("parent_step_index")?,
    ) {
        (Some(run_id), Some(step_id), Some(_)) => Some(WorkflowRunParent {
            run_id: WorkflowRunId(run_id),
            step_id,
        }),
        _ => None,
    };
    Ok(WorkflowRunSummary {
        run_id: WorkflowRunId(row.try_get("run_id")?),
        workflow: row.try_get("workflow")?,
        title: row.try_get("title")?,
        version: u32::try_from(row.try_get::<i64, _>("version")?).unwrap_or(0),
        trigger: WorkflowTrigger::parse(&trigger).unwrap_or(WorkflowTrigger::Manual),
        status: WorkflowRunStatus::parse(&status)
            .ok_or_else(|| StoreError(format!("unknown run status `{status}`")))?,
        detail: row.try_get("detail")?,
        created_at: parse_time(row.try_get("created_at")?).unwrap_or_default(),
        updated_at,
        finished_at: parse_time(row.try_get("finished_at")?),
        subject: row.try_get("subject")?,
        tags: row
            .try_get::<Option<&str>, _>("tags")?
            .and_then(|text| serde_json::from_str(text).ok())
            .unwrap_or_default(),
        parent,
        ask,
        wake_at,
        signal: current_step
            .as_ref()
            .zip(signal)
            .map(|(step_id, signal)| WorkflowSignalWait {
                step_id: step_id.clone(),
                name: signal.name,
                fields: signal.fields,
                waiting_since: started.unwrap_or(updated_at),
                expires_at: wake_at,
            }),
        current_step,
    })
}

fn step_from(row: &SqliteRow) -> Result<StepRow> {
    let index: i64 = row.try_get("step_index")?;
    let kind: String = row.try_get("kind")?;
    let status: String = row.try_get("status")?;
    let choices: Option<String> = row.try_get("ask_choices")?;
    let signal: Option<String> = row.try_get("signal")?;
    let child: Option<String> = row.try_get("child_run_id")?;
    Ok(StepRow {
        step_index: usize::try_from(index).unwrap_or(0),
        step_id: row.try_get("step_id")?,
        kind: serde_json::from_value(serde_json::Value::String(kind)).ok(),
        status: WorkflowStepStatus::parse(&status),
        output: row.try_get("output")?,
        exit_code: row
            .try_get::<Option<i64>, _>("exit_code")?
            .and_then(|code| i32::try_from(code).ok()),
        thread_id: row.try_get("thread_id")?,
        choice: row.try_get("choice")?,
        error: row.try_get("error")?,
        ask_title: row.try_get("ask_title")?,
        ask_body: row.try_get("ask_body")?,
        ask_choices: choices
            .and_then(|text| serde_json::from_str(&text).ok())
            .unwrap_or_default(),
        started_at: parse_time(row.try_get("started_at")?),
        finished_at: parse_time(row.try_get("finished_at")?),
        attempt: row
            .try_get::<Option<i64>, _>("attempt")?
            .and_then(|attempt| u32::try_from(attempt).ok())
            .unwrap_or(0),
        wake_at: parse_time(row.try_get("wake_at")?),
        child_run_id: child.map(WorkflowRunId),
        signal: signal.and_then(|text| serde_json::from_str(&text).ok()),
        work: row.try_get("work")?,
    })
}

fn index_of(index: usize) -> i64 {
    i64::try_from(index).unwrap_or(0)
}

fn kind_text(kind: WorkflowStepKind) -> String {
    serde_json::to_value(kind)
        .ok()
        .and_then(|value| value.as_str().map(str::to_owned))
        .unwrap_or_default()
}

/// The workflow store.
#[derive(Clone, Debug)]
pub struct Store {
    /// Reads.
    pool: SqlitePool,
    /// Every write, one at a time.
    writer: SqlitePool,
    /// Test failpoint: how many of the next step checkpoints fail.
    #[cfg(test)]
    fail_checkpoints: std::sync::Arc<std::sync::atomic::AtomicU32>,
    /// Test hook: holds the next read of a run's steps.
    #[cfg(test)]
    hold_steps: std::sync::Arc<std::sync::Mutex<Option<StepsHold>>>,
}

/// Holds a read of a run's steps (tests): it says it was `reached`, then waits
/// for its `release`.
#[cfg(test)]
#[derive(Clone, Debug, Default)]
pub struct StepsHold {
    pub reached: std::sync::Arc<tokio::sync::Notify>,
    pub release: std::sync::Arc<tokio::sync::Notify>,
}

/// Opens a transaction that holds the write lock from its first statement.
async fn immediate(writer: &SqlitePool) -> Result<Transaction<'static, Sqlite>> {
    Ok(writer.begin_with("BEGIN IMMEDIATE").await?)
}

impl Store {
    /// Opens (or creates) the database file.
    pub async fn open(path: &Path) -> Result<Self> {
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent).map_err(|error| StoreError(error.to_string()))?;
        }
        let options = rein_core::wal_store_options(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .busy_timeout(std::time::Duration::from_secs(5))
                .foreign_keys(true),
        );
        let pool = SqlitePoolOptions::new()
            .max_connections(4)
            .connect_with(options.clone())
            .await?;
        let writer = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        let store = Self::migrate(pool, writer).await?;
        // Refresh the planner's statistics once per open (ADR-209).
        rein_core::optimize_sqlite_on_open(&store.writer).await;
        Ok(store)
    }

    /// An in-memory store for tests.
    #[cfg(test)]
    pub async fn in_memory() -> Result<Self> {
        let options = SqliteConnectOptions::from_str("sqlite::memory:")?.foreign_keys(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        // One in-memory database is one connection: it reads and writes.
        Self::migrate(pool.clone(), pool).await
    }

    async fn migrate(pool: SqlitePool, writer: SqlitePool) -> Result<Self> {
        sqlx::raw_sql(SCHEMA).execute(&writer).await?;
        sqlx::raw_sql(forge_events::SCHEMA).execute(&writer).await?;
        // An older database gets the columns it lacks. Every one may be
        // empty (a missing queue time falls back to the creation time), so
        // its runs carry on as they were. Each is added on its own, so an
        // upgrade cut short finishes on the next open.
        for (table, column, kind) in ADDED_COLUMNS {
            let known = sqlx::query("SELECT 1 FROM pragma_table_info(?) WHERE name = ?")
                .bind(*table)
                .bind(*column)
                .fetch_optional(&writer)
                .await?;
            if known.is_none() {
                sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN {column} {kind}"))
                    .execute(&writer)
                    .await?;
            }
        }
        sqlx::raw_sql(ADDED_INDEXES).execute(&writer).await?;
        Ok(Self {
            pool,
            writer,
            #[cfg(test)]
            fail_checkpoints: std::sync::Arc::default(),
            #[cfg(test)]
            hold_steps: std::sync::Arc::default(),
        })
    }

    /// Holds the next read of a run's steps until it is released (tests).
    #[cfg(test)]
    pub fn hold_next_steps_read(&self) -> StepsHold {
        let hold = StepsHold::default();
        *self.hold_steps.lock().unwrap() = Some(hold.clone());
        hold
    }

    /// Makes the next `count` step checkpoints fail (tests).
    #[cfg(test)]
    pub fn fail_next_checkpoints(&self, count: u32) {
        self.fail_checkpoints
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    #[cfg(test)]
    fn checkpoint_failpoint(&self) -> Result<()> {
        use std::sync::atomic::Ordering;
        let mut left = self.fail_checkpoints.load(Ordering::SeqCst);
        let failed = loop {
            if left == 0 {
                break false;
            }
            match self.fail_checkpoints.compare_exchange(
                left,
                left - 1,
                Ordering::SeqCst,
                Ordering::SeqCst,
            ) {
                Ok(_) => break true,
                Err(actual) => left = actual,
            }
        };
        if failed {
            Err(StoreError("database is locked (test failpoint)".into()))
        } else {
            Ok(())
        }
    }

    #[cfg(not(test))]
    #[allow(clippy::unused_self, clippy::unnecessary_wraps)]
    fn checkpoint_failpoint(&self) -> Result<()> {
        Ok(())
    }

    /// Closes the pools.
    pub async fn close(&self) {
        self.pool.close().await;
        self.writer.close().await;
    }

    /// Inserts a new run.
    #[cfg(test)]
    pub async fn insert_run(&self, run: &RunRow) -> Result<()> {
        self.insert_run_with_slot(run, None).await
    }

    /// Inserts a new run and, for a scheduled one, moves its schedule to the
    /// next slot in the same transaction: a restart can neither start the
    /// slot twice nor lose it.
    pub async fn insert_run_with_slot(
        &self,
        run: &RunRow,
        slot: Option<(&str, &ScheduleSlot)>,
    ) -> Result<()> {
        let mut tx = immediate(&self.writer).await?;
        Self::write_run(&mut tx, run).await?;
        if let Some((workflow, slot)) = slot {
            Self::write_schedule(&mut tx, workflow, slot).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Inserts a child run and checkpoints its parent's `workflow` step as
    /// running it, in one transaction: a restart can neither start the child
    /// twice nor lose it. False when the parent is no longer at that step.
    pub async fn insert_child(
        &self,
        child: &RunRow,
        parent: &ParentRef,
        step: &StepRow,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.checkpoint_failpoint()?;
        let mut tx = immediate(&self.writer).await?;
        if !Self::run_is_at(&mut tx, &parent.run_id, parent.step_index).await? {
            return Ok(false);
        }
        Self::write_run(&mut tx, child).await?;
        Self::write_step_start(&mut tx, &parent.run_id, step, now).await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn write_run(tx: &mut Transaction<'_, Sqlite>, run: &RunRow) -> Result<()> {
        let parent = run.parent.as_ref();
        sqlx::query(
            "INSERT INTO workflow_runs (run_id, workflow, version, title, definition, trigger, payload, untrusted, status, step_index, detail, created_at, updated_at, finished_at, queued_at, subject, tags, parent_run_id, parent_step_id, parent_step_index, idempotency_key)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
        )
        .bind(&run.run_id.0)
        .bind(&run.workflow)
        .bind(i64::from(run.version))
        .bind(&run.title)
        .bind(&run.definition)
        .bind(run.trigger.as_str())
        .bind(&run.payload)
        .bind(i64::from(run.untrusted))
        .bind(run.status.as_str())
        .bind(i64::try_from(run.step_index).unwrap_or(0))
        .bind(&run.detail)
        .bind(time(run.created_at))
        .bind(time(run.updated_at))
        .bind(run.finished_at.map(time))
        .bind(time(run.created_at))
        .bind(&run.subject)
        .bind(
            (!run.tags.is_empty()).then(|| serde_json::to_string(&run.tags).unwrap_or_default()),
        )
        .bind(parent.map(|parent| parent.run_id.0.clone()))
        .bind(parent.map(|parent| parent.step_id.clone()))
        .bind(parent.map(|parent| index_of(parent.step_index)))
        .bind(&run.idempotency_key)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// The run of `workflow` started with this key.
    pub async fn run_by_key(&self, workflow: &str, key: &str) -> Result<Option<RunRow>> {
        let row = sqlx::query(&format!(
            "SELECT {RUN_COLUMNS} FROM workflow_runs WHERE workflow = ? AND idempotency_key = ?"
        ))
        .bind(workflow)
        .bind(key)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(run_from).transpose()
    }

    /// The newest run a step started, whatever became of it.
    pub async fn latest_child(
        &self,
        parent: &WorkflowRunId,
        step_index: usize,
    ) -> Result<Option<RunRow>> {
        let row = sqlx::query(&format!(
            "SELECT {RUN_COLUMNS} FROM workflow_runs WHERE parent_run_id = ? AND parent_step_index = ? \
             ORDER BY created_at DESC, run_id DESC LIMIT 1"
        ))
        .bind(&parent.0)
        .bind(index_of(step_index))
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(run_from).transpose()
    }

    /// The cancelled runs started below this one, at any depth: the ones whose
    /// command or turn may still be stopping.
    pub async fn cancelled_below(&self, run_id: &WorkflowRunId) -> Result<Vec<WorkflowRunId>> {
        let rows = sqlx::query(
            "WITH RECURSIVE below (run_id) AS (
                SELECT run_id FROM workflow_runs WHERE parent_run_id = ?
                UNION
                SELECT r.run_id FROM workflow_runs r JOIN below b ON r.parent_run_id = b.run_id)
             SELECT run_id FROM workflow_runs
             WHERE status = 'cancelled' AND run_id IN (SELECT run_id FROM below)",
        )
        .bind(&run_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| Ok(WorkflowRunId(row.try_get("run_id")?)))
            .collect()
    }

    /// Remembers that outside text reached a run, so later prompts wrap it.
    pub async fn mark_untrusted(&self, run_id: &WorkflowRunId) -> Result<()> {
        sqlx::query("UPDATE workflow_runs SET untrusted = 1 WHERE run_id = ?")
            .bind(&run_id.0)
            .execute(&self.writer)
            .await?;
        Ok(())
    }

    /// One run.
    pub async fn run(&self, run_id: &WorkflowRunId) -> Result<Option<RunRow>> {
        let row = sqlx::query(&format!(
            "SELECT {RUN_COLUMNS} FROM workflow_runs WHERE run_id = ?"
        ))
        .bind(&run_id.0)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(run_from).transpose()
    }

    /// Every active run, oldest first.
    pub async fn active_runs(&self) -> Result<Vec<RunRow>> {
        let rows = sqlx::query(&format!(
            "SELECT {RUN_COLUMNS} FROM workflow_runs WHERE status IN {ACTIVE} \
             ORDER BY created_at, run_id"
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(run_from).collect()
    }

    /// [`Self::find_runs`] by workflow alone.
    #[cfg(test)]
    pub async fn runs(
        &self,
        workflow: Option<&str>,
        limit: u32,
    ) -> Result<Vec<WorkflowRunSummary>> {
        let filter = RunFilter {
            workflow: workflow.map(str::to_owned),
            ..RunFilter::default()
        };
        self.find_runs(&filter, limit).await
    }

    /// Every matching active run plus the newest `limit` matching finished
    /// ones, newest first.
    ///
    /// One statement, so a run that finishes while the list is read appears
    /// once, on whichever side SQLite's snapshot puts it.
    pub async fn find_runs(
        &self,
        wanted: &RunFilter,
        limit: u32,
    ) -> Result<Vec<WorkflowRunSummary>> {
        let mut filter = String::new();
        if wanted.workflow.is_some() {
            filter.push_str(" AND workflow = ?");
        }
        if wanted.subject.is_some() {
            filter.push_str(" AND subject = ?");
        }
        for _ in &wanted.tags {
            filter.push_str(
                " AND EXISTS (SELECT 1 FROM json_each(workflow_runs.tags) AS tag WHERE tag.value = ?)",
            );
        }
        let sql = format!(
            "WITH selected AS (
                SELECT run_id, workflow, version, title, trigger, status, step_index, detail,
                       created_at, updated_at, finished_at, subject, tags, parent_run_id,
                       parent_step_id, parent_step_index FROM workflow_runs
                 WHERE (status IN {ACTIVE} {filter})
                    OR run_id IN (
                        SELECT run_id FROM workflow_runs
                        WHERE status NOT IN {ACTIVE} {filter}
                        ORDER BY created_at DESC, run_id DESC LIMIT ?)
             )
             SELECT {ASK_COLUMNS}, r.version, r.trigger, r.status, r.detail, r.created_at,
                    r.finished_at, r.subject, r.tags, r.parent_run_id, r.parent_step_id,
                    r.parent_step_index, s.kind, s.status AS step_status, s.signal
               FROM selected AS r LEFT JOIN workflow_steps AS s
                 ON r.status NOT IN ('succeeded', 'queued')
                AND s.run_id = r.run_id AND s.step_index = r.step_index
              ORDER BY r.created_at DESC, r.run_id DESC"
        );
        let mut query = sqlx::query(&sql);
        // The filter stands in the statement twice.
        for _ in 0..2 {
            let values = wanted.workflow.iter().chain(&wanted.subject);
            for value in values.chain(&wanted.tags) {
                query = query.bind(value);
            }
        }
        let rows = query.bind(i64::from(limit)).fetch_all(&self.pool).await?;
        rows.iter().map(summary_from).collect()
    }

    /// Ask times are compared after decoding, as for older timestamp formats.
    pub async fn asks(&self) -> Result<Vec<WorkflowAsk>> {
        let rows = sqlx::query(&format!(
            "SELECT {ASK_COLUMNS} FROM workflow_steps AS s JOIN workflow_runs AS r
                ON s.run_id = r.run_id AND s.step_index = r.step_index
              WHERE r.status = 'waiting' AND s.status = 'waiting' AND s.kind = 'ask'
              ORDER BY r.created_at, r.run_id"
        ))
        .fetch_all(&self.pool)
        .await?;
        let mut asks = rows.iter().map(ask_from).collect::<Result<Vec<_>>>()?;
        asks.sort_by_key(|ask| ask.asked_at);
        Ok(asks)
    }

    /// Active (running or waiting) and queued counts for one workflow.
    pub async fn counts(&self, workflow: &str) -> Result<(u32, u32)> {
        let row = sqlx::query(
            "SELECT
                SUM(CASE WHEN status IN ('running', 'waiting') THEN 1 ELSE 0 END) AS active,
                SUM(CASE WHEN status = 'queued' THEN 1 ELSE 0 END) AS queued
             FROM workflow_runs WHERE workflow = ?",
        )
        .bind(workflow)
        .fetch_one(&self.pool)
        .await?;
        let active: Option<i64> = row.try_get("active")?;
        let queued: Option<i64> = row.try_get("queued")?;
        Ok((
            u32::try_from(active.unwrap_or(0)).unwrap_or(0),
            u32::try_from(queued.unwrap_or(0)).unwrap_or(0),
        ))
    }

    /// The ids of a workflow's running and waiting runs.
    pub async fn active_ids(&self, workflow: &str) -> Result<Vec<WorkflowRunId>> {
        let rows = sqlx::query(
            "SELECT run_id FROM workflow_runs WHERE workflow = ?1 AND status IN ('running', 'waiting')
             UNION SELECT run_id FROM workflow_stops WHERE workflow = ?1",
        )
        .bind(workflow)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| Ok(WorkflowRunId(row.try_get("run_id")?)))
            .collect()
    }

    /// The run of a workflow that has waited longest for a slot. Queue order
    /// is when a run was queued, so a retried run waits behind the runs
    /// already in line.
    pub async fn oldest_queued(&self, workflow: &str) -> Result<Option<RunRow>> {
        let row = sqlx::query(&format!(
            "SELECT {RUN_COLUMNS} FROM workflow_runs WHERE workflow = ? AND status = 'queued' \
             ORDER BY COALESCE(queued_at, created_at), run_id LIMIT 1"
        ))
        .bind(workflow)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(run_from).transpose()
    }

    /// Moves a queued run to running. False when it was no longer queued.
    pub async fn admit(&self, run_id: &WorkflowRunId, now: DateTime<Utc>) -> Result<bool> {
        let done = sqlx::query(
            "UPDATE workflow_runs SET status = 'running', updated_at = ? WHERE run_id = ? AND status = 'queued'",
        )
        .bind(time(now))
        .bind(&run_id.0)
        .execute(&self.writer)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Every step checkpoint of a run, in order.
    pub async fn steps(&self, run_id: &WorkflowRunId) -> Result<Vec<StepRow>> {
        #[cfg(test)]
        {
            let hold = self.hold_steps.lock().unwrap().take();
            if let Some(hold) = hold {
                hold.reached.notify_one();
                hold.release.notified().await;
            }
        }
        let rows = sqlx::query(&format!(
            "SELECT {STEP_COLUMNS} FROM workflow_steps WHERE run_id = ? ORDER BY step_index"
        ))
        .bind(&run_id.0)
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(step_from).collect()
    }

    /// One step checkpoint.
    pub async fn step(&self, run_id: &WorkflowRunId, index: usize) -> Result<Option<StepRow>> {
        let row = sqlx::query(&format!(
            "SELECT {STEP_COLUMNS} FROM workflow_steps WHERE run_id = ? AND step_index = ?"
        ))
        .bind(&run_id.0)
        .bind(index_of(index))
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(step_from).transpose()
    }

    async fn run_is_active(
        tx: &mut Transaction<'_, Sqlite>,
        run_id: &WorkflowRunId,
    ) -> Result<bool> {
        let row = sqlx::query(&format!(
            "SELECT 1 FROM workflow_runs WHERE run_id = ? AND status IN {ACTIVE}"
        ))
        .bind(&run_id.0)
        .fetch_optional(&mut **tx)
        .await?;
        Ok(row.is_some())
    }

    /// Whether a run is active and at this step. A wait that times out checks
    /// it in the transaction that ends the step, so an answer or a signal that
    /// landed first keeps its result.
    async fn run_is_at(
        tx: &mut Transaction<'_, Sqlite>,
        run_id: &WorkflowRunId,
        index: usize,
    ) -> Result<bool> {
        let row = sqlx::query(&format!(
            "SELECT 1 FROM workflow_runs WHERE run_id = ? AND step_index = ? AND status IN {ACTIVE}"
        ))
        .bind(&run_id.0)
        .bind(index_of(index))
        .fetch_optional(&mut **tx)
        .await?;
        Ok(row.is_some())
    }

    /// Checkpoints that a step started: running (with an agent's thread id
    /// already chosen) or waiting (with the rendered question, or the time a
    /// sleep ends). Moves the run to running or waiting. A `signal` step whose
    /// signal is already here takes it in the same transaction. False when the
    /// run is no longer active at this step: a cancel won, or an answer or a
    /// signal moved the run on after the caller read it, and starting the step
    /// again would lose what it was given.
    pub async fn step_started(
        &self,
        run_id: &WorkflowRunId,
        step: &StepRow,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.checkpoint_failpoint()?;
        let mut tx = immediate(&self.writer).await?;
        if !Self::run_is_at(&mut tx, run_id, step.step_index).await? {
            return Ok(false);
        }
        Self::write_step_start(&mut tx, run_id, step, now).await?;
        if let Some(signal) = &step.signal {
            Self::take_signal(&mut tx, run_id, step.step_index, &signal.name, now).await?;
        }
        tx.commit().await?;
        Ok(true)
    }

    /// Replaces which turn a running agent step owns. False when the run is no
    /// longer active at that step.
    pub async fn save_work(
        &self,
        run_id: &WorkflowRunId,
        index: usize,
        work: String,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.checkpoint_failpoint()?;
        let mut tx = immediate(&self.writer).await?;
        if !Self::run_is_at(&mut tx, run_id, index).await? {
            return Ok(false);
        }
        sqlx::query("UPDATE workflow_steps SET work = ? WHERE run_id = ? AND step_index = ?")
            .bind(work)
            .bind(&run_id.0)
            .bind(index_of(index))
            .execute(&mut *tx)
            .await?;
        sqlx::query("UPDATE workflow_runs SET updated_at = ? WHERE run_id = ?")
            .bind(time(now))
            .bind(&run_id.0)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    async fn write_step_start(
        tx: &mut Transaction<'_, Sqlite>,
        run_id: &WorkflowRunId,
        step: &StepRow,
        now: DateTime<Utc>,
    ) -> Result<()> {
        let status = step.status.unwrap_or(WorkflowStepStatus::Running);
        sqlx::query(
            "INSERT INTO workflow_steps (run_id, step_index, step_id, kind, status, thread_id, ask_title, ask_body, ask_choices, started_at, attempt, wake_at, child_run_id, signal, work)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (run_id, step_index) DO UPDATE SET
                status = excluded.status, thread_id = excluded.thread_id,
                ask_title = excluded.ask_title, ask_body = excluded.ask_body,
                ask_choices = excluded.ask_choices, started_at = excluded.started_at,
                attempt = excluded.attempt, wake_at = excluded.wake_at,
                child_run_id = excluded.child_run_id, signal = excluded.signal,
                work = excluded.work,
                output = NULL, exit_code = NULL, choice = NULL, error = NULL, finished_at = NULL",
        )
        .bind(&run_id.0)
        .bind(i64::try_from(step.step_index).unwrap_or(0))
        .bind(&step.step_id)
        .bind(step.kind.map(kind_text).unwrap_or_default())
        .bind(status.as_str())
        .bind(&step.thread_id)
        .bind(&step.ask_title)
        .bind(&step.ask_body)
        .bind(
            (!step.ask_choices.is_empty())
                .then(|| serde_json::to_string(&step.ask_choices).unwrap_or_default()),
        )
        .bind(time(now))
        .bind(i64::from(step.attempt.max(1)))
        .bind(step.wake_at.map(time))
        .bind(step.child_run_id.as_ref().map(|child| child.0.clone()))
        .bind(
            step.signal
                .as_ref()
                .map(|signal| serde_json::to_string(signal).unwrap_or_default()),
        )
        .bind(&step.work)
        .execute(&mut **tx)
        .await?;
        // Only a question or a signal needs someone; a sleep passes by itself.
        let run_status = if status == WorkflowStepStatus::Waiting
            && matches!(
                step.kind,
                Some(WorkflowStepKind::Ask | WorkflowStepKind::Signal)
            ) {
            WorkflowRunStatus::Waiting
        } else {
            WorkflowRunStatus::Running
        };
        sqlx::query(
            "UPDATE workflow_runs SET status = ?, step_index = ?, updated_at = ? WHERE run_id = ?",
        )
        .bind(run_status.as_str())
        .bind(i64::try_from(step.step_index).unwrap_or(0))
        .bind(time(now))
        .bind(&run_id.0)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Checkpoints a failed attempt and when the next one starts. The step's
    /// result stays readable until then. False when the run is no longer
    /// active at this step.
    pub async fn step_retry(
        &self,
        run_id: &WorkflowRunId,
        step: &StepRow,
        outcome: &StepOutcome,
        wake_at: DateTime<Utc>,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.checkpoint_failpoint()?;
        let mut tx = immediate(&self.writer).await?;
        if !Self::run_is_at(&mut tx, run_id, step.step_index).await? {
            return Ok(false);
        }
        // An upsert: an attempt can fail before it was checkpointed as
        // started (a child whose queue is full).
        sqlx::query(
            "INSERT INTO workflow_steps (run_id, step_index, step_id, kind, status, output, exit_code, thread_id, error, started_at, finished_at, attempt, wake_at, child_run_id)
             VALUES (?, ?, ?, ?, 'waiting', ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (run_id, step_index) DO UPDATE SET
                status = excluded.status, output = excluded.output, exit_code = excluded.exit_code,
                thread_id = excluded.thread_id, error = excluded.error, choice = NULL,
                started_at = excluded.started_at, finished_at = excluded.finished_at,
                attempt = excluded.attempt, wake_at = excluded.wake_at,
                child_run_id = excluded.child_run_id",
        )
        .bind(&run_id.0)
        .bind(index_of(step.step_index))
        .bind(&step.step_id)
        .bind(step.kind.map(kind_text).unwrap_or_default())
        .bind(&outcome.output)
        .bind(outcome.exit_code.map(i64::from))
        .bind(&step.thread_id)
        .bind(&outcome.error)
        .bind(time(step.started_at.unwrap_or(now)))
        .bind(time(now))
        .bind(i64::from(step.attempt.max(1)))
        .bind(time(wake_at))
        .bind(step.child_run_id.as_ref().map(|child| child.0.clone()))
        .execute(&mut *tx)
        .await?;
        sqlx::query("UPDATE workflow_runs SET status = 'running', updated_at = ? WHERE run_id = ?")
            .bind(time(now))
            .bind(&run_id.0)
            .execute(&mut *tx)
            .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Gives a waiting step the oldest unread signal of its name and moves the
    /// run past it. False when none has arrived.
    async fn take_signal(
        tx: &mut Transaction<'_, Sqlite>,
        run_id: &WorkflowRunId,
        index: usize,
        name: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let row = sqlx::query(
            "SELECT seq, payload, untrusted FROM workflow_signals
             WHERE run_id = ? AND name = ? AND taken_at IS NULL ORDER BY seq LIMIT 1",
        )
        .bind(&run_id.0)
        .bind(name)
        .fetch_optional(&mut **tx)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let seq: i64 = row.try_get("seq")?;
        let payload: String = row.try_get("payload")?;
        let untrusted: i64 = row.try_get("untrusted")?;
        sqlx::query("UPDATE workflow_signals SET taken_at = ? WHERE seq = ?")
            .bind(time(now))
            .bind(seq)
            .execute(&mut **tx)
            .await?;
        sqlx::query(
            "UPDATE workflow_steps SET status = 'succeeded', output = ?, finished_at = ?, wake_at = NULL WHERE run_id = ? AND step_index = ?",
        )
        .bind(&payload)
        .bind(time(now))
        .bind(&run_id.0)
        .bind(index_of(index))
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE workflow_runs SET status = 'running', step_index = ?, updated_at = ?, untrusted = MAX(untrusted, ?) WHERE run_id = ?",
        )
        .bind(index_of(index + 1))
        .bind(time(now))
        .bind(untrusted)
        .bind(&run_id.0)
        .execute(&mut **tx)
        .await?;
        Ok(true)
    }

    /// Stores a signal and, when the run waits for it right now, moves the run
    /// on, in one transaction. `steps` are the indexes of the run's `signal`
    /// steps of this name; one that comes before its step is reached is kept
    /// for it. Sending the same id again changes nothing.
    pub async fn signal(
        &self,
        run_id: &WorkflowRunId,
        signal: &NewSignal,
        steps: &[usize],
        now: DateTime<Utc>,
    ) -> std::result::Result<(), SignalError> {
        let mut tx = immediate(&self.writer).await?;
        let sent = sqlx::query(
            "SELECT name, payload FROM workflow_signals WHERE run_id = ? AND signal_id = ?",
        )
        .bind(&run_id.0)
        .bind(&signal.signal_id)
        .fetch_optional(&mut *tx)
        .await?;
        if let Some(sent) = sent {
            let name: String = sent.try_get("name")?;
            let payload: String = sent.try_get("payload")?;
            let json = |text: &str| serde_json::from_str::<serde_json::Value>(text).ok();
            return if name == signal.name && json(&payload) == json(&signal.payload) {
                Ok(())
            } else {
                Err(SignalError::IdReused)
            };
        }
        let run = sqlx::query(&format!(
            "SELECT step_index FROM workflow_runs WHERE run_id = ? AND status IN {ACTIVE}"
        ))
        .bind(&run_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(run) = run else {
            return Err(SignalError::NotWaiting);
        };
        let at: i64 = run.try_get("step_index")?;
        let at = usize::try_from(at).unwrap_or(0);
        let left = steps.iter().filter(|step| **step >= at).count();
        if left == 0 {
            return Err(SignalError::NotWaiting);
        }
        let unread: i64 = sqlx::query(
            "SELECT COUNT(*) AS unread FROM workflow_signals WHERE run_id = ? AND name = ? AND taken_at IS NULL",
        )
        .bind(&run_id.0)
        .bind(&signal.name)
        .fetch_one(&mut *tx)
        .await?
        .try_get("unread")?;
        if usize::try_from(unread).unwrap_or(usize::MAX) >= left {
            return Err(SignalError::AlreadySent);
        }
        sqlx::query(
            "INSERT INTO workflow_signals (run_id, signal_id, name, payload, untrusted, received_at) VALUES (?, ?, ?, ?, ?, ?)",
        )
        .bind(&run_id.0)
        .bind(&signal.signal_id)
        .bind(&signal.name)
        .bind(&signal.payload)
        .bind(i64::from(signal.untrusted))
        .bind(time(now))
        .execute(&mut *tx)
        .await?;
        let waiting = sqlx::query(
            "SELECT 1 FROM workflow_steps WHERE run_id = ? AND step_index = ? AND kind = 'signal' AND status = 'waiting'",
        )
        .bind(&run_id.0)
        .bind(index_of(at))
        .fetch_optional(&mut *tx)
        .await?;
        if waiting.is_some() && steps.contains(&at) {
            Self::take_signal(&mut tx, run_id, at, &signal.name, now).await?;
        }
        tx.commit().await?;
        Ok(())
    }

    /// Commits a step's result and the run's next position in one
    /// transaction. False when the run is no longer active at this step: a
    /// cancel won, or an answer or signal landed before its timeout.
    pub async fn step_finished(
        &self,
        run_id: &WorkflowRunId,
        step: &StepRow,
        outcome: &StepOutcome,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.checkpoint_failpoint()?;
        let mut tx = immediate(&self.writer).await?;
        if !Self::run_is_at(&mut tx, run_id, step.step_index).await? {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO workflow_steps (run_id, step_index, step_id, kind, status, output, exit_code, thread_id, choice, error, started_at, finished_at, attempt)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (run_id, step_index) DO UPDATE SET
                status = excluded.status, output = excluded.output, exit_code = excluded.exit_code,
                choice = excluded.choice, error = excluded.error, finished_at = excluded.finished_at,
                wake_at = NULL,
                thread_id = COALESCE(excluded.thread_id, workflow_steps.thread_id),
                started_at = COALESCE(workflow_steps.started_at, excluded.started_at)",
        )
        .bind(&run_id.0)
        .bind(i64::try_from(step.step_index).unwrap_or(0))
        .bind(&step.step_id)
        .bind(step.kind.map(kind_text).unwrap_or_default())
        .bind(outcome.status.as_str())
        .bind(&outcome.output)
        .bind(outcome.exit_code.map(i64::from))
        .bind(&step.thread_id)
        .bind(&outcome.choice)
        .bind(&outcome.error)
        .bind(time(step.started_at.unwrap_or(now)))
        .bind(time(now))
        .bind((step.attempt > 0).then(|| i64::from(step.attempt)))
        .execute(&mut *tx)
        .await?;
        let finished = outcome.run_status.is_terminal().then(|| time(now));
        sqlx::query(
            "UPDATE workflow_runs SET status = ?, step_index = ?, detail = ?, updated_at = ?, finished_at = ? WHERE run_id = ?",
        )
        .bind(outcome.run_status.as_str())
        .bind(i64::try_from(outcome.next_index).unwrap_or(0))
        .bind(&outcome.detail)
        .bind(time(now))
        .bind(finished)
        .bind(&run_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Ends a run with no step left to run (every step done).
    pub async fn finish(
        &self,
        run_id: &WorkflowRunId,
        status: WorkflowRunStatus,
        detail: Option<String>,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let done = sqlx::query(&format!(
            "UPDATE workflow_runs SET status = ?, detail = ?, updated_at = ?, finished_at = ? WHERE run_id = ? AND status IN {ACTIVE}"
        ))
        .bind(status.as_str())
        .bind(detail)
        .bind(time(now))
        .bind(time(now))
        .bind(&run_id.0)
        .execute(&self.writer)
        .await?;
        Ok(done.rows_affected() == 1)
    }

    /// Replaces a run's detail without touching its status.
    pub async fn set_detail(
        &self,
        run_id: &WorkflowRunId,
        detail: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<()> {
        sqlx::query("UPDATE workflow_runs SET detail = ?, updated_at = ? WHERE run_id = ?")
            .bind(detail)
            .bind(time(now))
            .bind(&run_id.0)
            .execute(&self.writer)
            .await?;
        Ok(())
    }

    /// Records an answer and moves the run past its question, atomically.
    pub async fn answer(
        &self,
        run_id: &WorkflowRunId,
        step_id: &str,
        choice: &str,
        now: DateTime<Utc>,
    ) -> std::result::Result<usize, AnswerError> {
        let store = |error: sqlx::Error| AnswerError::Store(error.to_string());
        let mut tx = immediate(&self.writer)
            .await
            .map_err(|error| AnswerError::Store(error.0))?;
        let row = sqlx::query(&format!(
            "SELECT {STEP_COLUMNS} FROM workflow_steps
             WHERE run_id = ? AND step_id = ? AND status = 'waiting' AND kind = 'ask'
                AND EXISTS (SELECT 1 FROM workflow_runs r WHERE r.run_id = ? AND r.status = 'waiting')"
        ))
        .bind(&run_id.0)
        .bind(step_id)
        .bind(&run_id.0)
        .fetch_optional(&mut *tx)
        .await
        .map_err(store)?;
        let Some(row) = row else {
            return Err(AnswerError::NotWaiting);
        };
        let step = step_from(&row).map_err(|error| AnswerError::Store(error.0))?;
        if !step.ask_choices.iter().any(|known| known == choice) {
            return Err(AnswerError::BadChoice(step.ask_choices));
        }
        let index = i64::try_from(step.step_index).unwrap_or(0);
        sqlx::query(
            "UPDATE workflow_steps SET status = 'succeeded', choice = ?, output = ?, finished_at = ?, wake_at = NULL WHERE run_id = ? AND step_index = ?",
        )
        .bind(choice)
        .bind(choice)
        .bind(time(now))
        .bind(&run_id.0)
        .bind(index)
        .execute(&mut *tx)
        .await
        .map_err(store)?;
        sqlx::query(
            "UPDATE workflow_runs SET status = 'running', step_index = ?, updated_at = ? WHERE run_id = ?",
        )
        .bind(index + 1)
        .bind(time(now))
        .bind(&run_id.0)
        .execute(&mut *tx)
        .await
        .map_err(store)?;
        tx.commit().await.map_err(store)?;
        Ok(step.step_index)
    }

    /// Cancels an active run and every active run it started, at any depth,
    /// with their running or waiting steps, in one transaction: a restart
    /// never finds a child still going under a cancelled parent. Returns what
    /// it ended, the run itself first; empty when the run was not active.
    pub async fn cancel(
        &self,
        run_id: &WorkflowRunId,
        now: DateTime<Utc>,
    ) -> Result<Vec<CancelledRun>> {
        let mut tx = immediate(&self.writer).await?;
        let mut cancelled = Vec::new();
        let mut next = vec![run_id.0.clone()];
        while let Some(id) = next.pop() {
            let row = sqlx::query(&format!(
                "SELECT workflow, step_index FROM workflow_runs WHERE run_id = ? AND status IN {ACTIVE}"
            ))
            .bind(&id)
            .fetch_optional(&mut *tx)
            .await?;
            // An ended run is not walked through: what it started and a
            // person retried since is that person's.
            let Some(row) = row else {
                continue;
            };
            let index: i64 = row.try_get("step_index")?;
            let run = CancelledRun {
                run_id: WorkflowRunId(id),
                workflow: row.try_get("workflow")?,
                step_index: usize::try_from(index).unwrap_or(0),
            };
            Self::write_cancel(&mut tx, &run.run_id, now).await?;
            let children = sqlx::query("SELECT run_id FROM workflow_runs WHERE parent_run_id = ?")
                .bind(&run.run_id.0)
                .fetch_all(&mut *tx)
                .await?;
            for child in &children {
                next.push(child.try_get("run_id")?);
            }
            cancelled.push(run);
        }
        tx.commit().await?;
        Ok(cancelled)
    }

    async fn write_cancel(
        tx: &mut Transaction<'_, Sqlite>,
        run_id: &WorkflowRunId,
        now: DateTime<Utc>,
    ) -> Result<()> {
        // A running agent step's turn must still be stopped after the run is
        // terminal. Saved in the same write, so a restart that cuts the stop
        // short finds it and neither continues the turn nor hands the slot on.
        sqlx::query(
            "INSERT OR REPLACE INTO workflow_stops (run_id, workflow, thread_id, work)
             SELECT r.run_id, r.workflow, s.thread_id, s.work FROM workflow_runs r
             JOIN workflow_steps s ON s.run_id = r.run_id AND s.step_index = r.step_index
             WHERE r.run_id = ? AND s.kind = 'agent' AND s.status = 'running' AND s.thread_id IS NOT NULL",
        )
        .bind(&run_id.0)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE workflow_steps SET status = 'cancelled', finished_at = ?, wake_at = NULL WHERE run_id = ? AND status IN ('running', 'waiting')",
        )
        .bind(time(now))
        .bind(&run_id.0)
        .execute(&mut **tx)
        .await?;
        sqlx::query(
            "UPDATE workflow_runs SET status = 'cancelled', detail = ?, updated_at = ?, finished_at = ? WHERE run_id = ?",
        )
        .bind(super::CANCELLED)
        .bind(time(now))
        .bind(time(now))
        .bind(&run_id.0)
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Cancelled runs whose agent turn has not been seen to stop yet.
    pub async fn pending_stops(&self) -> Result<Vec<PendingStop>> {
        let rows = sqlx::query("SELECT run_id, workflow, thread_id, work FROM workflow_stops")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                Ok(PendingStop {
                    run_id: WorkflowRunId(row.try_get("run_id")?),
                    workflow: row.try_get("workflow")?,
                    thread_id: row.try_get("thread_id")?,
                    work: row.try_get("work")?,
                })
            })
            .collect()
    }

    /// Forgets a run's pending stop once its turn has ended.
    pub async fn clear_stop(&self, run_id: &WorkflowRunId) -> Result<()> {
        sqlx::query("DELETE FROM workflow_stops WHERE run_id = ?")
            .bind(&run_id.0)
            .execute(&self.writer)
            .await?;
        Ok(())
    }

    /// Marks a run's running step interrupted and fails the run.
    pub async fn interrupt(
        &self,
        run_id: &WorkflowRunId,
        index: usize,
        reason: &str,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let mut tx = immediate(&self.writer).await?;
        if !Self::run_is_active(&mut tx, run_id).await? {
            return Ok(false);
        }
        sqlx::query(
            "UPDATE workflow_steps SET status = 'interrupted', error = ?, finished_at = ? WHERE run_id = ? AND step_index = ?",
        )
        .bind(reason)
        .bind(time(now))
        .bind(&run_id.0)
        .bind(i64::try_from(index).unwrap_or(0))
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE workflow_runs SET status = 'failed', detail = ?, updated_at = ?, finished_at = ? WHERE run_id = ?",
        )
        .bind(reason)
        .bind(time(now))
        .bind(time(now))
        .bind(&run_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Queues a failed run again from its failed step, dropping that step's
    /// checkpoint and keeping every earlier one. False when it is not failed.
    pub async fn retry(&self, run_id: &WorkflowRunId, now: DateTime<Utc>) -> Result<bool> {
        let mut tx = immediate(&self.writer).await?;
        let row = sqlx::query(
            "SELECT step_index FROM workflow_runs WHERE run_id = ? AND status = 'failed'",
        )
        .bind(&run_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(false);
        };
        let index: i64 = row.try_get("step_index")?;
        sqlx::query("DELETE FROM workflow_steps WHERE run_id = ? AND step_index >= ?")
            .bind(&run_id.0)
            .bind(index)
            .execute(&mut *tx)
            .await?;
        sqlx::query(
            "UPDATE workflow_runs SET status = 'queued', detail = NULL, updated_at = ?, finished_at = NULL, queued_at = ? WHERE run_id = ?",
        )
        .bind(time(now))
        .bind(time(now))
        .bind(&run_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Deletes the oldest finished runs of a workflow beyond `keep`. A child
    /// stays while its parent is active, which may still have to read its
    /// result.
    pub async fn prune(&self, workflow: &str, keep: u32) -> Result<()> {
        const FINISHED: &str = "('succeeded','stopped','failed','cancelled')";
        sqlx::query(&format!(
            "DELETE FROM workflow_runs WHERE run_id IN (
                SELECT run_id FROM workflow_runs WHERE workflow = ? AND status IN {FINISHED}
                ORDER BY created_at DESC, run_id DESC LIMIT -1 OFFSET ?)
             AND (parent_run_id IS NULL OR parent_run_id NOT IN (
                SELECT run_id FROM workflow_runs WHERE status NOT IN {FINISHED}))"
        ))
        .bind(workflow)
        .bind(i64::from(keep))
        .execute(&self.writer)
        .await?;
        Ok(())
    }

    /// A workflow's trigger state.
    pub async fn trigger(&self, workflow: &str) -> Result<TriggerRow> {
        let row = sqlx::query("SELECT * FROM workflow_triggers WHERE workflow = ?")
            .bind(workflow)
            .fetch_optional(&self.pool)
            .await?;
        let Some(row) = row else {
            return Ok(TriggerRow::default());
        };
        Ok(TriggerRow {
            webhook_secret: row.try_get("webhook_secret")?,
            schedule_key: row.try_get("schedule_key")?,
            anchor: parse_time(row.try_get("anchor")?),
            next_at: parse_time(row.try_get("next_at")?),
        })
    }

    /// Every stored webhook secret, by workflow.
    pub async fn webhook_secrets(&self) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query(
            "SELECT workflow, webhook_secret FROM workflow_triggers WHERE webhook_secret IS NOT NULL",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| Ok((row.try_get("workflow")?, row.try_get("webhook_secret")?)))
            .collect()
    }

    async fn write_schedule(
        tx: &mut Transaction<'_, Sqlite>,
        workflow: &str,
        slot: &ScheduleSlot,
    ) -> Result<()> {
        sqlx::query(
            "INSERT INTO workflow_triggers (workflow, schedule_key, anchor, next_at) VALUES (?, ?, ?, ?)
             ON CONFLICT (workflow) DO UPDATE SET schedule_key = excluded.schedule_key,
                anchor = excluded.anchor, next_at = excluded.next_at",
        )
        .bind(workflow)
        .bind(&slot.key)
        .bind(slot.anchor.map(time))
        .bind(slot.next_at.map(time))
        .execute(&mut **tx)
        .await?;
        Ok(())
    }

    /// Saves a schedule's next slot. Only the schedule columns are written,
    /// so it never undoes a webhook path rotated meanwhile.
    pub async fn set_schedule(&self, workflow: &str, slot: &ScheduleSlot) -> Result<()> {
        let mut tx = immediate(&self.writer).await?;
        Self::write_schedule(&mut tx, workflow, slot).await?;
        tx.commit().await?;
        Ok(())
    }

    /// The workflow's webhook secret, storing `candidate` when it has none.
    /// Two callers at once end up with the same secret.
    pub async fn ensure_webhook_secret(&self, workflow: &str, candidate: &str) -> Result<String> {
        let row = sqlx::query(
            "INSERT INTO workflow_triggers (workflow, webhook_secret) VALUES (?, ?)
             ON CONFLICT (workflow) DO UPDATE SET
                webhook_secret = COALESCE(workflow_triggers.webhook_secret, excluded.webhook_secret)
             RETURNING webhook_secret",
        )
        .bind(workflow)
        .bind(candidate)
        .fetch_one(&self.writer)
        .await?;
        Ok(row.try_get("webhook_secret")?)
    }

    /// Replaces the workflow's webhook secret. Only that column is written.
    pub async fn rotate_webhook_secret(&self, workflow: &str, secret: &str) -> Result<()> {
        sqlx::query(
            "INSERT INTO workflow_triggers (workflow, webhook_secret) VALUES (?, ?)
             ON CONFLICT (workflow) DO UPDATE SET webhook_secret = excluded.webhook_secret",
        )
        .bind(workflow)
        .bind(secret)
        .execute(&self.writer)
        .await?;
        Ok(())
    }

    /// One of a workflow's stored values.
    pub async fn value(&self, workflow: &str, key: &str) -> Result<Option<String>> {
        let row = sqlx::query("SELECT value FROM workflow_values WHERE workflow = ? AND key = ?")
            .bind(workflow)
            .bind(key)
            .fetch_optional(&self.pool)
            .await?;
        Ok(row.map(|row| row.try_get("value")).transpose()?)
    }

    /// A workflow's stored values whose keys start with `prefix`, by key.
    pub async fn values(&self, workflow: &str, prefix: &str) -> Result<Vec<(String, String)>> {
        let rows = sqlx::query(
            "SELECT key, value FROM workflow_values
             WHERE workflow = ? AND substr(key, 1, length(?)) = ? ORDER BY key",
        )
        .bind(workflow)
        .bind(prefix)
        .bind(prefix)
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| Ok((row.try_get("key")?, row.try_get("value")?)))
            .collect()
    }

    /// Stores a value under a key. False when the key is new and the workflow
    /// already has `most` of them.
    pub async fn set_value(
        &self,
        workflow: &str,
        key: &str,
        value: &str,
        most: u32,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        let done = sqlx::query(
            "INSERT INTO workflow_values (workflow, key, value, updated_at)
             SELECT ?1, ?2, ?3, ?4
             WHERE EXISTS (SELECT 1 FROM workflow_values WHERE workflow = ?1 AND key = ?2)
                OR (SELECT COUNT(*) FROM workflow_values WHERE workflow = ?1) < ?5
             ON CONFLICT (workflow, key) DO UPDATE SET
                value = excluded.value, updated_at = excluded.updated_at",
        )
        .bind(workflow)
        .bind(key)
        .bind(value)
        .bind(time(now))
        .bind(i64::from(most))
        .execute(&self.writer)
        .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Deletes a value. False when there was none.
    pub async fn delete_value(&self, workflow: &str, key: &str) -> Result<bool> {
        let done = sqlx::query("DELETE FROM workflow_values WHERE workflow = ? AND key = ?")
            .bind(workflow)
            .bind(key)
            .execute(&self.writer)
            .await?;
        Ok(done.rows_affected() > 0)
    }

    /// Replaces a workflow's whole trigger state (tests).
    #[cfg(test)]
    pub async fn set_trigger(&self, workflow: &str, trigger: &TriggerRow) -> Result<()> {
        sqlx::query(
            "INSERT INTO workflow_triggers (workflow, webhook_secret, schedule_key, anchor, next_at)
             VALUES (?, ?, ?, ?, ?)
             ON CONFLICT (workflow) DO UPDATE SET webhook_secret = excluded.webhook_secret,
                schedule_key = excluded.schedule_key, anchor = excluded.anchor, next_at = excluded.next_at",
        )
        .bind(workflow)
        .bind(&trigger.webhook_secret)
        .bind(&trigger.schedule_key)
        .bind(trigger.anchor.map(time))
        .bind(trigger.next_at.map(time))
        .execute(&self.writer)
        .await?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_file_store_bounds_its_log_and_syncs_checkpoints_fully() {
        let dir = tempfile::tempdir().unwrap();
        let store = Store::open(&dir.path().join("workflows.db")).await.unwrap();
        for pool in [&store.pool, &store.writer] {
            for (name, value) in rein_core::WAL_STORE_PRAGMAS {
                let found = rein_core::read_pragma(pool, name).await.unwrap();
                assert_eq!(
                    found, value,
                    "{name}: WAL, NORMAL, full checkpoint syncs, a capped log"
                );
            }
        }
    }

    fn run(id: &str, status: WorkflowRunStatus, at: i64) -> RunRow {
        let created = DateTime::from_timestamp(at, 0).unwrap();
        RunRow {
            run_id: WorkflowRunId(id.into()),
            workflow: "w".into(),
            version: 1,
            title: "W".into(),
            definition: String::new(),
            trigger: WorkflowTrigger::Manual,
            payload: "{}".into(),
            untrusted: false,
            status,
            step_index: 0,
            detail: None,
            created_at: created,
            updated_at: created,
            finished_at: None,
            subject: None,
            tags: Vec::new(),
            parent: None,
            idempotency_key: None,
        }
    }

    /// Makes every reader connection read the schema, then adds `column` to
    /// `workflow_runs` from another connection, so each reader holds a stale
    /// schema when it next prepares a statement.
    async fn make_every_reader_stale(store: &Store, path: &Path, column: &str) {
        let max = store.pool.options().get_max_connections() as usize;
        let mut held = Vec::new();
        for _ in 0..max {
            let mut conn = store.pool.acquire().await.unwrap();
            sqlx::query("SELECT 1 FROM workflow_runs LIMIT 1")
                .fetch_all(&mut *conn)
                .await
                .unwrap();
            held.push(conn);
        }
        let other = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(path))
            .await
            .unwrap();
        sqlx::query(&format!(
            "ALTER TABLE workflow_runs ADD COLUMN {column} TEXT"
        ))
        .execute(&other)
        .await
        .unwrap();
        other.close().await;
        drop(held);
        // A dropped connection goes back to the pool on a task of its own.
        for _ in 0..200 {
            if store.pool.num_idle() == max {
                break;
            }
            tokio::time::sleep(std::time::Duration::from_millis(10)).await;
        }
        assert_eq!(store.pool.num_idle(), max);
    }

    /// SQLite re-prepares a statement whose table changed after its
    /// connection read the schema. A `*` that grew then has more columns than
    /// sqlx counted at prepare time, which panicked the connection's worker
    /// and dropped the read's rows. Run reads name their columns, so a column
    /// added by another connection (an upgrade) leaves them working.
    #[tokio::test]
    async fn a_column_added_on_another_connection_leaves_run_reads_working() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("workflows.db");
        let store = Store::open(&path).await.unwrap();
        store
            .insert_run(&run("a", WorkflowRunStatus::Queued, 1))
            .await
            .unwrap();

        // Each read runs first after its own column change, so no earlier
        // read has refreshed the connection it lands on.
        let id = WorkflowRunId("a".into());
        make_every_reader_stale(&store, &path, "later_run").await;
        assert_eq!(store.run(&id).await.unwrap().unwrap().run_id, id);
        make_every_reader_stale(&store, &path, "later_active").await;
        assert_eq!(store.active_runs().await.unwrap().len(), 1);
        make_every_reader_stale(&store, &path, "later_runs").await;
        assert_eq!(store.runs(Some("w"), 10).await.unwrap().len(), 1);
        make_every_reader_stale(&store, &path, "later_all").await;
        assert_eq!(store.runs(None, 10).await.unwrap().len(), 1);
        make_every_reader_stale(&store, &path, "later_queued").await;
        assert_eq!(store.oldest_queued("w").await.unwrap().unwrap().run_id, id);
    }

    #[tokio::test]
    async fn a_cancel_wins_over_a_late_step_result() {
        let store = Store::in_memory().await.unwrap();
        let now = Utc::now();
        store
            .insert_run(&run("a", WorkflowRunStatus::Running, 1))
            .await
            .unwrap();
        let step = StepRow {
            step_index: 0,
            step_id: "s".into(),
            kind: Some(WorkflowStepKind::Shell),
            status: Some(WorkflowStepStatus::Running),
            ..StepRow::default()
        };
        assert!(
            store
                .step_started(&run("a", WorkflowRunStatus::Running, 1).run_id, &step, now)
                .await
                .unwrap()
        );
        let id = WorkflowRunId("a".into());
        assert_eq!(store.cancel(&id, now).await.unwrap().len(), 1);
        assert!(
            store.cancel(&id, now).await.unwrap().is_empty(),
            "only once"
        );
        let late = StepOutcome {
            status: WorkflowStepStatus::Succeeded,
            output: Some("done".into()),
            exit_code: Some(0),
            choice: None,
            error: None,
            run_status: WorkflowRunStatus::Succeeded,
            next_index: 1,
            detail: None,
        };
        assert!(!store.step_finished(&id, &step, &late, now).await.unwrap());
        let stored = store.run(&id).await.unwrap().unwrap();
        assert_eq!(stored.status, WorkflowRunStatus::Cancelled);
        let steps = store.steps(&id).await.unwrap();
        assert_eq!(steps[0].status, Some(WorkflowStepStatus::Cancelled));
        assert_eq!(steps[0].output, None);
    }

    #[tokio::test]
    async fn an_answer_is_taken_once_and_only_from_the_choices() {
        let store = Store::in_memory().await.unwrap();
        let now = Utc::now();
        let id = WorkflowRunId("a".into());
        store
            .insert_run(&RunRow {
                step_index: 2,
                ..run("a", WorkflowRunStatus::Running, 1)
            })
            .await
            .unwrap();
        let ask = StepRow {
            step_index: 2,
            step_id: "ship".into(),
            kind: Some(WorkflowStepKind::Ask),
            status: Some(WorkflowStepStatus::Waiting),
            ask_title: Some("Ship?".into()),
            ask_choices: vec!["Ship".into(), "Hold".into()],
            ..StepRow::default()
        };
        assert!(store.step_started(&id, &ask, now).await.unwrap());
        assert_eq!(
            store.run(&id).await.unwrap().unwrap().status,
            WorkflowRunStatus::Waiting
        );
        assert_eq!(
            store.answer(&id, "ship", "Maybe", now).await,
            Err(AnswerError::BadChoice(vec!["Ship".into(), "Hold".into()]))
        );
        assert_eq!(store.answer(&id, "ship", "Hold", now).await, Ok(2));
        assert_eq!(
            store.answer(&id, "ship", "Ship", now).await,
            Err(AnswerError::NotWaiting)
        );
        let stored = store.run(&id).await.unwrap().unwrap();
        assert_eq!(stored.status, WorkflowRunStatus::Running);
        assert_eq!(stored.step_index, 3);
        let step = store.step(&id, 2).await.unwrap().unwrap();
        assert_eq!(step.choice.as_deref(), Some("Hold"));
    }

    #[tokio::test]
    async fn the_list_and_open_questions_only_read_the_current_step() {
        let store = Store::in_memory().await.unwrap();
        let now = Utc::now();
        let row = run("ask", WorkflowRunStatus::Running, 1);
        store.insert_run(&row).await.unwrap();
        let ask = StepRow {
            step_id: "approve".into(),
            kind: Some(WorkflowStepKind::Ask),
            status: Some(WorkflowStepStatus::Waiting),
            ask_title: Some("Ready?".into()),
            ask_choices: vec!["yes".into(), "no".into()],
            ..StepRow::default()
        };
        assert!(store.step_started(&row.run_id, &ask, now).await.unwrap());
        // The definition, payload and step output are deliberately unreadable
        // as strings. A list must still read the question without them.
        sqlx::query("UPDATE workflow_runs SET definition = x'ff', payload = x'ff'")
            .execute(&store.pool)
            .await
            .unwrap();
        sqlx::query("UPDATE workflow_steps SET work = x'ff', output = x'ff'")
            .execute(&store.pool)
            .await
            .unwrap();
        let runs = store.runs(None, 1).await.unwrap();
        let asks = store.asks().await.unwrap();
        assert_eq!(asks.len(), 1);
        assert_eq!(runs[0].ask.as_ref(), Some(&asks[0]));
        assert_eq!(asks[0].title, "Ready?");
        sqlx::query("UPDATE workflow_runs SET step_index = 1")
            .execute(&store.pool)
            .await
            .unwrap();
        assert!(store.asks().await.unwrap().is_empty());
        assert!(store.runs(None, 1).await.unwrap()[0].current_step.is_none());
    }

    #[tokio::test]
    async fn retention_keeps_a_status_this_version_cannot_read() {
        let store = Store::in_memory().await.unwrap();
        store
            .insert_run(&run("future", WorkflowRunStatus::Succeeded, 1))
            .await
            .unwrap();
        sqlx::query("UPDATE workflow_runs SET status='future'")
            .execute(&store.writer)
            .await
            .unwrap();
        store.prune("w", 0).await.unwrap();
        assert_eq!(
            sqlx::query_scalar::<_, i64>("SELECT count(*) FROM workflow_runs")
                .fetch_one(&store.pool)
                .await
                .unwrap(),
            1
        );
    }

    #[tokio::test]
    async fn runs_list_every_active_run_and_the_newest_finished_ones() {
        let store = Store::in_memory().await.unwrap();
        store
            .insert_run(&run("old-active", WorkflowRunStatus::Queued, 1))
            .await
            .unwrap();
        for at in 2..6 {
            store
                .insert_run(&run(
                    &format!("done-{at}"),
                    WorkflowRunStatus::Succeeded,
                    at,
                ))
                .await
                .unwrap();
        }
        let runs = store.runs(Some("w"), 2).await.unwrap();
        let ids: Vec<&str> = runs.iter().map(|run| run.run_id.0.as_str()).collect();
        assert_eq!(ids, ["done-5", "done-4", "old-active"]);
        store.prune("w", 1).await.unwrap();
        let runs = store.runs(None, 100).await.unwrap();
        let ids: Vec<&str> = runs.iter().map(|run| run.run_id.0.as_str()).collect();
        assert_eq!(ids, ["done-5", "old-active"]);
        assert_eq!(store.counts("w").await.unwrap(), (0, 1));
    }

    /// The real file, with its pool of readers and its writer, under writes
    /// that overlap: each run's step finishing, a cancel racing it, and
    /// answers. None of them may come back "database is locked".
    #[tokio::test(flavor = "multi_thread", worker_threads = 4)]
    async fn overlapping_checkpoints_on_the_file_store_all_land() {
        let dir = tempfile::tempdir().expect("dir");
        let store = Store::open(&dir.path().join(DB_FILE)).await.expect("open");
        let now = Utc::now();
        const RUNS: usize = 24;
        for index in 0..RUNS {
            let id = format!("r{index}");
            store
                .insert_run(&run(&id, WorkflowRunStatus::Running, index as i64))
                .await
                .unwrap();
            let step = if index % 3 == 2 {
                StepRow {
                    step_index: 0,
                    step_id: "ask".into(),
                    kind: Some(WorkflowStepKind::Ask),
                    status: Some(WorkflowStepStatus::Waiting),
                    ask_title: Some("Go?".into()),
                    ask_choices: vec!["Yes".into(), "No".into()],
                    ..StepRow::default()
                }
            } else {
                StepRow {
                    step_index: 0,
                    step_id: "s".into(),
                    kind: Some(WorkflowStepKind::Shell),
                    status: Some(WorkflowStepStatus::Running),
                    ..StepRow::default()
                }
            };
            assert!(
                store
                    .step_started(&WorkflowRunId(id), &step, now)
                    .await
                    .unwrap()
            );
        }
        let mut tasks = Vec::new();
        for index in 0..RUNS {
            let id = WorkflowRunId(format!("r{index}"));
            match index % 3 {
                // A step finishing while a cancel lands on the same run.
                0 => {
                    let (a, b) = (store.clone(), store.clone());
                    let (first, second) = (id.clone(), id);
                    tasks.push(tokio::spawn(async move {
                        let step = StepRow {
                            step_index: 0,
                            step_id: "s".into(),
                            kind: Some(WorkflowStepKind::Shell),
                            ..StepRow::default()
                        };
                        let outcome = StepOutcome {
                            status: WorkflowStepStatus::Succeeded,
                            output: Some("ok".into()),
                            exit_code: Some(0),
                            choice: None,
                            error: None,
                            run_status: WorkflowRunStatus::Running,
                            next_index: 1,
                            detail: None,
                        };
                        a.step_finished(&first, &step, &outcome, Utc::now())
                            .await
                            .map(|_| ())
                    }));
                    tasks.push(tokio::spawn(async move {
                        b.cancel(&second, Utc::now()).await.map(|_| ())
                    }));
                }
                1 => {
                    let a = store.clone();
                    tasks.push(tokio::spawn(async move {
                        let step = StepRow {
                            step_index: 0,
                            step_id: "s".into(),
                            kind: Some(WorkflowStepKind::Shell),
                            ..StepRow::default()
                        };
                        let outcome = StepOutcome {
                            status: WorkflowStepStatus::Succeeded,
                            output: Some("ok".into()),
                            exit_code: Some(0),
                            choice: None,
                            error: None,
                            run_status: WorkflowRunStatus::Succeeded,
                            next_index: 1,
                            detail: None,
                        };
                        a.step_finished(&id, &step, &outcome, Utc::now())
                            .await
                            .map(|_| ())
                    }));
                }
                _ => {
                    let (a, b) = (store.clone(), store.clone());
                    let (first, second) = (id.clone(), id);
                    tasks.push(tokio::spawn(async move {
                        match a.answer(&first, "ask", "Yes", Utc::now()).await {
                            Ok(_) | Err(AnswerError::NotWaiting) => Ok(()),
                            Err(AnswerError::Store(error)) => Err(StoreError(error)),
                            Err(AnswerError::BadChoice(_)) => panic!("a known choice"),
                        }
                    }));
                    tasks.push(tokio::spawn(async move {
                        b.cancel(&second, Utc::now()).await.map(|_| ())
                    }));
                }
            }
        }
        for task in tasks {
            task.await.expect("task").expect("every write lands");
        }
        for index in 0..RUNS {
            let id = WorkflowRunId(format!("r{index}"));
            let stored = store.run(&id).await.unwrap().unwrap();
            let step = store.step(&id, 0).await.unwrap().unwrap();
            match index % 3 {
                0 | 2 => assert!(
                    matches!(
                        (stored.status, step.status),
                        (
                            WorkflowRunStatus::Cancelled,
                            Some(WorkflowStepStatus::Cancelled)
                        ) | (
                            WorkflowRunStatus::Cancelled,
                            Some(WorkflowStepStatus::Succeeded)
                        )
                    ),
                    "{index}: {:?} {:?}",
                    stored.status,
                    step.status
                ),
                _ => assert_eq!(stored.status, WorkflowRunStatus::Succeeded),
            }
        }
        store.close().await;
    }

    #[tokio::test]
    async fn schedule_writes_never_touch_the_webhook_path() {
        let store = Store::in_memory().await.unwrap();
        let first = store.ensure_webhook_secret("w", "one").await.unwrap();
        assert_eq!(first, "one");
        // A second caller keeps the stored secret.
        assert_eq!(
            store.ensure_webhook_secret("w", "two").await.unwrap(),
            "one"
        );
        let slot = ScheduleSlot {
            key: "k".into(),
            anchor: Some(Utc::now()),
            next_at: Some(Utc::now()),
        };
        store.set_schedule("w", &slot).await.unwrap();
        store.rotate_webhook_secret("w", "three").await.unwrap();
        // A schedule write computed before the rotation lands after it.
        store.set_schedule("w", &slot).await.unwrap();
        let mut run = run("a", WorkflowRunStatus::Queued, 1);
        run.workflow = "w".into();
        let later = ScheduleSlot {
            next_at: Some(Utc::now() + chrono::Duration::hours(1)),
            ..slot
        };
        store
            .insert_run_with_slot(&run, Some(("w", &later)))
            .await
            .unwrap();
        let trigger = store.trigger("w").await.unwrap();
        assert_eq!(trigger.webhook_secret.as_deref(), Some("three"));
        assert_eq!(trigger.schedule_key.as_deref(), Some("k"));
        // The run and its schedule's next slot were saved together.
        assert_eq!(
            trigger.next_at,
            later.next_at.map(|at| parse_time(Some(time(at))).unwrap())
        );
        assert!(store.run(&run.run_id).await.unwrap().is_some());
    }

    #[tokio::test]
    async fn retry_drops_the_failed_checkpoint_and_keeps_earlier_ones() {
        let store = Store::in_memory().await.unwrap();
        let now = Utc::now();
        let id = WorkflowRunId("a".into());
        store
            .insert_run(&run("a", WorkflowRunStatus::Running, 1))
            .await
            .unwrap();
        let first = StepRow {
            step_index: 0,
            step_id: "one".into(),
            kind: Some(WorkflowStepKind::Shell),
            ..StepRow::default()
        };
        let ok = StepOutcome {
            status: WorkflowStepStatus::Succeeded,
            output: Some("1".into()),
            exit_code: Some(0),
            choice: None,
            error: None,
            run_status: WorkflowRunStatus::Running,
            next_index: 1,
            detail: None,
        };
        store.step_finished(&id, &first, &ok, now).await.unwrap();
        let second = StepRow {
            step_index: 1,
            step_id: "two".into(),
            kind: Some(WorkflowStepKind::Shell),
            status: Some(WorkflowStepStatus::Running),
            ..StepRow::default()
        };
        store.step_started(&id, &second, now).await.unwrap();
        assert!(store.interrupt(&id, 1, "stopped", now).await.unwrap());
        assert!(store.retry(&id, now).await.unwrap());
        let stored = store.run(&id).await.unwrap().unwrap();
        assert_eq!(stored.status, WorkflowRunStatus::Queued);
        assert_eq!(stored.step_index, 1);
        let steps = store.steps(&id).await.unwrap();
        assert_eq!(steps.len(), 1);
        assert_eq!(steps[0].output.as_deref(), Some("1"));
        assert!(!store.retry(&id, now).await.unwrap(), "only a failed run");
    }

    /// `workflows.db` as the first release wrote it, with a run waiting on a
    /// question: it opens, keeps the run and takes the new features.
    #[tokio::test]
    async fn an_older_database_gains_the_new_columns_and_keeps_its_runs() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join(DB_FILE);
        let old = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(
                SqliteConnectOptions::new()
                    .filename(&path)
                    .create_if_missing(true),
            )
            .await
            .unwrap();
        sqlx::raw_sql(
            r#"
CREATE TABLE workflow_runs (
    run_id TEXT PRIMARY KEY, workflow TEXT NOT NULL, version INTEGER NOT NULL,
    title TEXT NOT NULL, definition TEXT NOT NULL, trigger TEXT NOT NULL,
    payload TEXT NOT NULL, untrusted INTEGER NOT NULL, status TEXT NOT NULL,
    step_index INTEGER NOT NULL, detail TEXT, created_at TEXT NOT NULL,
    updated_at TEXT NOT NULL, finished_at TEXT
);
CREATE TABLE workflow_steps (
    run_id TEXT NOT NULL REFERENCES workflow_runs (run_id) ON DELETE CASCADE,
    step_index INTEGER NOT NULL, step_id TEXT NOT NULL, kind TEXT NOT NULL,
    status TEXT NOT NULL, output TEXT, exit_code INTEGER, thread_id TEXT,
    choice TEXT, error TEXT, ask_title TEXT, ask_body TEXT, ask_choices TEXT,
    started_at TEXT, finished_at TEXT, PRIMARY KEY (run_id, step_index)
);
INSERT INTO workflow_runs VALUES ('old', 'w', 1, 'W', '', 'manual', '{}', 0, 'waiting', 0,
    NULL, '2026-12-14T00:00:00Z', '2026-12-14T00:00:00Z', NULL);
INSERT INTO workflow_steps (run_id, step_index, step_id, kind, status, ask_title, ask_choices)
    VALUES ('old', 0, 'go', 'ask', 'waiting', 'Go?', '["Yes","No"]');
"#,
        )
        .execute(&old)
        .await
        .unwrap();
        old.close().await;

        let id = WorkflowRunId("old".into());
        // Twice: the second open finds everything in place.
        for _ in 0..2 {
            let store = Store::open(&path).await.unwrap();
            let kept = store.run(&id).await.unwrap().unwrap();
            assert_eq!(kept.status, WorkflowRunStatus::Waiting);
            assert_eq!((kept.subject, kept.parent), (None, None));
            assert!(kept.tags.is_empty());
            let step = store.step(&id, 0).await.unwrap().unwrap();
            assert_eq!((step.attempt, step.wake_at), (0, None));
            store.close().await;
        }
        let store = Store::open(&path).await.unwrap();
        assert_eq!(store.answer(&id, "go", "Yes", Utc::now()).await, Ok(0));
        let mut tagged = run("new", WorkflowRunStatus::Queued, 2);
        tagged.tags = vec!["app".into()];
        store.insert_run(&tagged).await.unwrap();
        let filter = RunFilter {
            tags: vec!["app".into()],
            ..RunFilter::default()
        };
        let found = store.find_runs(&filter, 10).await.unwrap();
        assert_eq!(found.len(), 1);
        assert_eq!(found[0].run_id, tagged.run_id);
        assert_eq!(found[0].tags, tagged.tags);
        assert_eq!(store.run(&tagged.run_id).await.unwrap(), Some(tagged));
        store.close().await;
    }

    #[tokio::test]
    async fn runs_are_found_by_every_tag_and_the_exact_subject() {
        let store = Store::in_memory().await.unwrap();
        for (id, tags, subject, status) in [
            (
                "a",
                vec!["app", "ci"],
                Some("v1"),
                WorkflowRunStatus::Queued,
            ),
            ("b", vec!["app"], Some("v1"), WorkflowRunStatus::Succeeded),
            (
                "c",
                vec!["app", "ci"],
                Some("v10"),
                WorkflowRunStatus::Succeeded,
            ),
            ("d", vec![], None, WorkflowRunStatus::Queued),
        ] {
            let mut row = run(id, status, 1);
            row.tags = tags.into_iter().map(str::to_owned).collect();
            row.subject = subject.map(str::to_owned);
            store.insert_run(&row).await.unwrap();
        }
        let find = |tags: &[&str], subject: Option<&str>| RunFilter {
            workflow: Some("w".into()),
            tags: tags.iter().map(|tag| (*tag).to_owned()).collect(),
            subject: subject.map(str::to_owned),
        };
        for (filter, expected) in [
            (find(&["app"], None), vec!["c", "b", "a"]),
            (find(&["app", "ci"], None), vec!["c", "a"]),
            (find(&[], Some("v1")), vec!["b", "a"]),
            (find(&["ci"], Some("v1")), vec!["a"]),
            (find(&["ap"], None), vec![]),
        ] {
            let found = store.find_runs(&filter, 10).await.unwrap();
            let ids: Vec<&str> = found.iter().map(|run| run.run_id.0.as_str()).collect();
            assert_eq!(ids, expected, "{filter:?}");
        }
    }

    fn signal(id: &str, payload: &str) -> NewSignal {
        NewSignal {
            signal_id: id.into(),
            name: "deployed".into(),
            payload: payload.into(),
            untrusted: false,
        }
    }

    fn signal_step(index: usize) -> StepRow {
        StepRow {
            step_index: index,
            step_id: format!("s{index}"),
            kind: Some(WorkflowStepKind::Signal),
            status: Some(WorkflowStepStatus::Waiting),
            signal: Some(SignalSpec {
                name: "deployed".into(),
                fields: Vec::new(),
            }),
            ..StepRow::default()
        }
    }

    #[tokio::test]
    async fn a_signal_is_kept_until_its_step_and_taken_once() {
        let store = Store::in_memory().await.unwrap();
        let now = Utc::now();
        let id = WorkflowRunId("a".into());
        let mut row = run("a", WorkflowRunStatus::Running, 1);
        row.step_index = 1;
        store.insert_run(&row).await.unwrap();
        // Two steps wait for it, neither started: two are kept, not three.
        let steps = [1, 2];
        let send = |signal: NewSignal| {
            let (store, id) = (store.clone(), id.clone());
            async move { store.signal(&id, &signal, &steps, now).await }
        };
        assert_eq!(send(signal("one", r#"{"n":1}"#)).await, Ok(()));
        assert_eq!(send(signal("one", r#"{"n":1}"#)).await, Ok(()), "again");
        assert_eq!(
            send(signal("one", r#"{"n":2}"#)).await,
            Err(SignalError::IdReused)
        );
        assert_eq!(send(signal("two", r#"{"n":2}"#)).await, Ok(()));
        assert_eq!(
            send(signal("three", "{}")).await,
            Err(SignalError::AlreadySent)
        );
        // The first step takes the oldest as it starts.
        assert!(store.step_started(&id, &signal_step(1), now).await.unwrap());
        let at = store.run(&id).await.unwrap().unwrap();
        assert_eq!((at.status, at.step_index), (WorkflowRunStatus::Running, 2));
        let step = store.step(&id, 1).await.unwrap().unwrap();
        assert_eq!(step.status, Some(WorkflowStepStatus::Succeeded));
        assert_eq!(step.output.as_deref(), Some(r#"{"n":1}"#));
        assert!(store.step_started(&id, &signal_step(2), now).await.unwrap());
        assert_eq!(
            store.step(&id, 2).await.unwrap().unwrap().output.as_deref(),
            Some(r#"{"n":2}"#)
        );
        assert_eq!(
            send(signal("late", "{}")).await,
            Err(SignalError::NotWaiting)
        );
    }

    /// A timeout decided on a stale read never undoes the answer or signal
    /// that landed first.
    #[tokio::test]
    async fn a_timeout_loses_to_a_signal_that_landed_first() {
        let store = Store::in_memory().await.unwrap();
        let now = Utc::now();
        let id = WorkflowRunId("a".into());
        store
            .insert_run(&run("a", WorkflowRunStatus::Running, 1))
            .await
            .unwrap();
        let step = signal_step(0);
        store.step_started(&id, &step, now).await.unwrap();
        assert_eq!(
            store.run(&id).await.unwrap().unwrap().status,
            WorkflowRunStatus::Waiting
        );
        let mut outside = signal("one", "{}");
        outside.untrusted = true;
        store.signal(&id, &outside, &[0], now).await.unwrap();
        let timed_out = StepOutcome {
            status: WorkflowStepStatus::Failed,
            output: None,
            exit_code: None,
            choice: None,
            error: Some("too late".into()),
            run_status: WorkflowRunStatus::Failed,
            next_index: 0,
            detail: None,
        };
        assert!(
            !store
                .step_finished(&id, &step, &timed_out, now)
                .await
                .unwrap()
        );
        let stored = store.run(&id).await.unwrap().unwrap();
        assert_eq!(
            (stored.status, stored.step_index),
            (WorkflowRunStatus::Running, 1)
        );
        assert!(stored.untrusted, "a signal from outside marks the run");
    }

    #[tokio::test]
    async fn a_cancel_takes_the_whole_tree_and_a_child_outlives_the_prune() {
        let store = Store::in_memory().await.unwrap();
        let now = Utc::now();
        let step = |child: &str| StepRow {
            step_index: 0,
            step_id: "call".into(),
            kind: Some(WorkflowStepKind::Workflow),
            status: Some(WorkflowStepStatus::Running),
            child_run_id: Some(WorkflowRunId(child.into())),
            ..StepRow::default()
        };
        let parent = |id: &str| ParentRef {
            run_id: WorkflowRunId(id.into()),
            step_id: "call".into(),
            step_index: 0,
        };
        store
            .insert_run(&run("top", WorkflowRunStatus::Running, 1))
            .await
            .unwrap();
        for (id, above) in [("mid", "top"), ("low", "mid")] {
            let mut child = run(id, WorkflowRunStatus::Queued, 2);
            child.workflow = id.into();
            child.parent = Some(parent(above));
            assert!(
                store
                    .insert_child(&child, &parent(above), &step(id), now)
                    .await
                    .unwrap()
            );
        }
        let mut ended = run("ended", WorkflowRunStatus::Succeeded, 3);
        ended.workflow = "mid".into();
        ended.parent = Some(parent("top"));
        store.insert_run(&ended).await.unwrap();
        store.prune("mid", 0).await.unwrap();
        assert!(
            store.run(&ended.run_id).await.unwrap().is_some(),
            "its parent is still active"
        );
        assert_eq!(
            store
                .latest_child(&WorkflowRunId("top".into()), 0)
                .await
                .unwrap()
                .unwrap()
                .run_id,
            ended.run_id
        );
        let cancelled = store
            .cancel(&WorkflowRunId("top".into()), now)
            .await
            .unwrap();
        let ids: Vec<&str> = cancelled.iter().map(|run| run.run_id.0.as_str()).collect();
        assert_eq!(ids, ["top", "mid", "low"]);
        assert_eq!(
            store
                .cancelled_below(&WorkflowRunId("top".into()))
                .await
                .unwrap()
                .len(),
            2
        );
        // A child cannot start under a cancelled parent.
        let mut late = run("late", WorkflowRunStatus::Queued, 4);
        late.parent = Some(parent("top"));
        assert!(
            !store
                .insert_child(&late, &parent("top"), &step("late"), now)
                .await
                .unwrap()
        );
        assert!(store.run(&late.run_id).await.unwrap().is_none());
        store.prune("mid", 0).await.unwrap();
        assert!(store.run(&ended.run_id).await.unwrap().is_none());
    }

    #[tokio::test]
    async fn stored_values_are_kept_per_workflow_up_to_a_limit() {
        let store = Store::in_memory().await.unwrap();
        let now = Utc::now();
        assert!(store.set_value("w", "a.1", "x", 2, now).await.unwrap());
        assert!(store.set_value("w", "a.2", "y", 2, now).await.unwrap());
        assert!(!store.set_value("w", "b", "z", 2, now).await.unwrap());
        assert!(store.set_value("w", "a.1", "new", 2, now).await.unwrap());
        assert!(store.set_value("other", "b", "z", 2, now).await.unwrap());
        assert_eq!(
            store.value("w", "a.1").await.unwrap().as_deref(),
            Some("new")
        );
        assert_eq!(store.values("w", "a.").await.unwrap().len(), 2);
        assert!(store.values("w", "a%").await.unwrap().is_empty());
        assert!(store.delete_value("w", "a.1").await.unwrap());
        assert!(!store.delete_value("w", "a.1").await.unwrap());
        assert_eq!(store.value("w", "a.1").await.unwrap(), None);
    }
}
