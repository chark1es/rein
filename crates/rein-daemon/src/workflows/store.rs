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

use std::path::Path;
use std::str::FromStr;

use chrono::{DateTime, Utc};
use rein_protocol::{
    WorkflowRunId, WorkflowRunStatus, WorkflowStepKind, WorkflowStepStatus, WorkflowTrigger,
};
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
    queued_at TEXT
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
    thread_id TEXT NOT NULL
);
"#;

const ACTIVE: &str = "('queued', 'running', 'waiting')";
/// The columns a run is read from. Reads name them rather than `*`: SQLite
/// re-prepares a statement whose table changed after the connection read the
/// schema (an upgrade adding `queued_at` on the writer while a reader holds
/// the old schema), and a `*` that grew then has more columns than sqlx
/// counted when it prepared it, which panics its worker thread (WP66).
const RUN_COLUMNS: &str = "run_id, workflow, version, title, definition, trigger, payload, \
    untrusted, status, step_index, detail, created_at, updated_at, finished_at";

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
    /// The payload came from a webhook.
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
    })
}

fn step_from(row: &SqliteRow) -> Result<StepRow> {
    let index: i64 = row.try_get("step_index")?;
    let kind: String = row.try_get("kind")?;
    let status: String = row.try_get("status")?;
    let choices: Option<String> = row.try_get("ask_choices")?;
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
    })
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
        // A database from before runs had a queue time gets the column; a
        // missing value falls back to the creation time.
        let columns = sqlx::query("SELECT name FROM pragma_table_info('workflow_runs')")
            .fetch_all(&writer)
            .await?;
        if !columns.iter().any(|row| {
            row.try_get::<String, _>("name")
                .is_ok_and(|name| name == "queued_at")
        }) {
            sqlx::query("ALTER TABLE workflow_runs ADD COLUMN queued_at TEXT")
                .execute(&writer)
                .await?;
        }
        Ok(Self {
            pool,
            writer,
            #[cfg(test)]
            fail_checkpoints: std::sync::Arc::default(),
        })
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
        sqlx::query(
            "INSERT INTO workflow_runs (run_id, workflow, version, title, definition, trigger, payload, untrusted, status, step_index, detail, created_at, updated_at, finished_at, queued_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)",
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
        .execute(&mut *tx)
        .await?;
        if let Some((workflow, slot)) = slot {
            Self::write_schedule(&mut tx, workflow, slot).await?;
        }
        tx.commit().await?;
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

    /// Every active run plus the newest `limit` finished ones, newest first.
    ///
    /// One statement, so a run that finishes while the list is read appears
    /// once, on whichever side SQLite's snapshot puts it.
    pub async fn runs(&self, workflow: Option<&str>, limit: u32) -> Result<Vec<RunRow>> {
        let filter = if workflow.is_some() {
            "AND workflow = ?"
        } else {
            ""
        };
        let sql = format!(
            "SELECT {RUN_COLUMNS} FROM workflow_runs
             WHERE (status IN {ACTIVE} {filter})
                OR run_id IN (
                    SELECT run_id FROM workflow_runs
                    WHERE status NOT IN {ACTIVE} {filter}
                    ORDER BY created_at DESC, run_id DESC LIMIT ?)
             ORDER BY created_at DESC, run_id DESC"
        );
        let mut query = sqlx::query(&sql);
        if let Some(workflow) = workflow {
            query = query.bind(workflow).bind(workflow);
        }
        let rows = query.bind(i64::from(limit)).fetch_all(&self.pool).await?;
        rows.iter().map(run_from).collect()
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
            "SELECT run_id FROM workflow_runs WHERE workflow = ? AND status IN ('running', 'waiting')",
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
        let rows = sqlx::query("SELECT * FROM workflow_steps WHERE run_id = ? ORDER BY step_index")
            .bind(&run_id.0)
            .fetch_all(&self.pool)
            .await?;
        rows.iter().map(step_from).collect()
    }

    /// One step checkpoint.
    pub async fn step(&self, run_id: &WorkflowRunId, index: usize) -> Result<Option<StepRow>> {
        let row = sqlx::query("SELECT * FROM workflow_steps WHERE run_id = ? AND step_index = ?")
            .bind(&run_id.0)
            .bind(i64::try_from(index).unwrap_or(0))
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

    /// Checkpoints that a step started: running (with an agent's thread id
    /// already chosen) or waiting (with the rendered question). Moves the run
    /// to running or waiting. False when the run is no longer active.
    pub async fn step_started(
        &self,
        run_id: &WorkflowRunId,
        step: &StepRow,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.checkpoint_failpoint()?;
        let mut tx = immediate(&self.writer).await?;
        if !Self::run_is_active(&mut tx, run_id).await? {
            return Ok(false);
        }
        let status = step.status.unwrap_or(WorkflowStepStatus::Running);
        sqlx::query(
            "INSERT INTO workflow_steps (run_id, step_index, step_id, kind, status, thread_id, ask_title, ask_body, ask_choices, started_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (run_id, step_index) DO UPDATE SET
                status = excluded.status, thread_id = excluded.thread_id,
                ask_title = excluded.ask_title, ask_body = excluded.ask_body,
                ask_choices = excluded.ask_choices, started_at = excluded.started_at,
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
        .execute(&mut *tx)
        .await?;
        let run_status = if status == WorkflowStepStatus::Waiting {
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
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(true)
    }

    /// Commits a step's result and the run's next position in one
    /// transaction. False when the run is no longer active (a cancel won).
    pub async fn step_finished(
        &self,
        run_id: &WorkflowRunId,
        step: &StepRow,
        outcome: &StepOutcome,
        now: DateTime<Utc>,
    ) -> Result<bool> {
        self.checkpoint_failpoint()?;
        let mut tx = immediate(&self.writer).await?;
        if !Self::run_is_active(&mut tx, run_id).await? {
            return Ok(false);
        }
        sqlx::query(
            "INSERT INTO workflow_steps (run_id, step_index, step_id, kind, status, output, exit_code, thread_id, choice, error, started_at, finished_at)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT (run_id, step_index) DO UPDATE SET
                status = excluded.status, output = excluded.output, exit_code = excluded.exit_code,
                choice = excluded.choice, error = excluded.error, finished_at = excluded.finished_at,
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
        let row = sqlx::query(
            "SELECT s.* FROM workflow_steps s JOIN workflow_runs r ON r.run_id = s.run_id
             WHERE s.run_id = ? AND s.step_id = ? AND s.status = 'waiting' AND r.status = 'waiting'",
        )
        .bind(&run_id.0)
        .bind(step_id)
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
            "UPDATE workflow_steps SET status = 'succeeded', choice = ?, output = ?, finished_at = ? WHERE run_id = ? AND step_index = ?",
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

    /// Cancels an active run and its running or waiting step. Returns the
    /// status it had, or `None` when it was not active.
    pub async fn cancel(
        &self,
        run_id: &WorkflowRunId,
        now: DateTime<Utc>,
    ) -> Result<Option<WorkflowRunStatus>> {
        let mut tx = immediate(&self.writer).await?;
        let row = sqlx::query(&format!(
            "SELECT status FROM workflow_runs WHERE run_id = ? AND status IN {ACTIVE}"
        ))
        .bind(&run_id.0)
        .fetch_optional(&mut *tx)
        .await?;
        let Some(row) = row else {
            return Ok(None);
        };
        let status: String = row.try_get("status")?;
        // A running agent step's turn must still be stopped after the run is
        // terminal. Saved in the same write, so a restart that cuts the stop
        // short finds it and neither continues the turn nor hands the slot on.
        sqlx::query(
            "INSERT OR REPLACE INTO workflow_stops (run_id, workflow, thread_id)
             SELECT r.run_id, r.workflow, s.thread_id FROM workflow_runs r
             JOIN workflow_steps s ON s.run_id = r.run_id AND s.step_index = r.step_index
             WHERE r.run_id = ? AND s.kind = 'agent' AND s.status = 'running' AND s.thread_id IS NOT NULL",
        )
        .bind(&run_id.0)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE workflow_steps SET status = 'cancelled', finished_at = ? WHERE run_id = ? AND status IN ('running', 'waiting')",
        )
        .bind(time(now))
        .bind(&run_id.0)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "UPDATE workflow_runs SET status = 'cancelled', detail = ?, updated_at = ?, finished_at = ? WHERE run_id = ?",
        )
        .bind(super::CANCELLED)
        .bind(time(now))
        .bind(time(now))
        .bind(&run_id.0)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(WorkflowRunStatus::parse(&status))
    }

    /// Cancelled runs whose agent turn has not been seen to stop yet.
    pub async fn pending_stops(&self) -> Result<Vec<PendingStop>> {
        let rows = sqlx::query("SELECT run_id, workflow, thread_id FROM workflow_stops")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                Ok(PendingStop {
                    run_id: WorkflowRunId(row.try_get("run_id")?),
                    workflow: row.try_get("workflow")?,
                    thread_id: row.try_get("thread_id")?,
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

    /// Deletes the oldest finished runs of a workflow beyond `keep`.
    pub async fn prune(&self, workflow: &str, keep: u32) -> Result<()> {
        sqlx::query(&format!(
            "DELETE FROM workflow_runs WHERE run_id IN (
                SELECT run_id FROM workflow_runs WHERE workflow = ? AND status NOT IN {ACTIVE}
                ORDER BY created_at DESC, run_id DESC LIMIT -1 OFFSET ?)"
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
        assert_eq!(
            store.cancel(&id, now).await.unwrap(),
            Some(WorkflowRunStatus::Running)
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
            .insert_run(&run("a", WorkflowRunStatus::Running, 1))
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
}
