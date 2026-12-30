//! SQLite-backed ledger, limits and schedules.
//!
//! The ledger is append-only: a row id is stable and a retry of the same row is
//! ignored. Proxy rows are stored next to self-metered rows, with a `deduped`
//! flag that records whether the proxy report was already covered by an
//! observation of the harness stream.

use std::collections::HashSet;
use std::path::Path;

use chrono::{DateTime, Utc};
use rein_protocol::{
    CostSource, HarnessKind, LimitSource, ResumeFailover, ResumeSchedule, ResumeState, RuntimeMode,
    ThreadId, UsageProvenance,
};
use serde_json::Value;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row as _, SqlitePool};

use crate::limits::LimitRecord;

/// Ledger storage failures.
#[derive(Debug, thiserror::Error)]
pub enum StoreError {
    /// SQLite failed.
    #[error("meter database error: {0}")]
    Database(#[from] sqlx::Error),
    /// A path could not be prepared.
    #[error("meter path error: {0}")]
    Io(#[from] std::io::Error),
    /// A stored JSON payload did not parse.
    #[error("meter data is corrupt: {0}")]
    Data(String),
    /// A stored JSON payload was not valid JSON.
    #[error("meter JSON error: {0}")]
    Json(#[from] serde_json::Error),
}

/// One durable usage row.
#[derive(Clone, Debug, PartialEq)]
pub struct UsageRow {
    /// Stable row id, used to make sync idempotent.
    pub row_id: String,
    /// Thread the turn belonged to.
    pub thread_id: Option<String>,
    /// Parent thread when this row belongs to a subagent child.
    ///
    /// Thread-scoped reports roll children up through this column; the row is
    /// still attributed to the child for its own report.
    pub parent_thread_id: Option<String>,
    /// Run within the thread.
    pub run_id: Option<String>,
    /// Workspace path.
    pub workspace: Option<String>,
    /// Machine id or host label.
    pub machine: Option<String>,
    /// Account/provider label, never a secret.
    pub account: Option<String>,
    /// Harness slug.
    pub harness: Option<String>,
    /// Model id.
    pub model: Option<String>,
    /// Provider that served the call.
    pub provider: Option<String>,
    /// Credential identity, when known.
    pub credential: Option<String>,
    /// Whether rein observed this or the proxy reported it.
    pub source: UsageProvenance,
    /// Proxy request id or other correlation key.
    pub correlation_id: Option<String>,
    /// Prompt tokens, including cached input.
    pub tokens_in: u64,
    /// Completion tokens.
    pub tokens_out: u64,
    /// Cached read input tokens.
    pub tokens_cached_read: u64,
    /// Cached creation input tokens.
    pub tokens_cached_creation: u64,
    /// Cost in millionths of a US dollar.
    pub cost_micros: u64,
    /// Where the cost came from.
    pub cost_source: CostSource,
    /// Price-table version when estimated.
    pub price_table: Option<String>,
    /// Time to first token.
    pub ttft_ms: Option<u64>,
    /// Output tokens per generation second.
    pub tps: Option<f64>,
    /// Generation time, excluding tool time.
    pub generation_ms: u64,
    /// Wall-clock turn time.
    pub wall_ms: u64,
    /// Turn start.
    pub started_at: DateTime<Utc>,
    /// Turn end.
    pub completed_at: DateTime<Utc>,
    /// Event timestamp used for buckets.
    pub ts: DateTime<Utc>,
    /// Raw provider payload, for reconciliation.
    pub raw: Option<Value>,
    /// A proxy row already covered by a self-metered row.
    pub deduped: bool,
    /// Whether rein-connect accepted the row.
    pub synced: bool,
}

impl UsageRow {
    /// The connect sync projection of this row.
    pub fn to_sync_row(&self) -> rein_protocol::UsageSyncRow {
        rein_protocol::UsageSyncRow {
            row_id: self.row_id.clone(),
            thread_id: self.thread_id.clone(),
            run_id: self.run_id.clone(),
            workspace: self.workspace.clone(),
            machine: self.machine.clone(),
            account: self.account.clone(),
            harness: self.harness.clone(),
            model: self.model.clone(),
            provider: self.provider.clone(),
            credential: self.credential.clone(),
            source: self.source,
            correlation_id: self.correlation_id.clone(),
            tokens_in: self.tokens_in,
            tokens_out: self.tokens_out,
            tokens_cached_read: self.tokens_cached_read,
            tokens_cached_creation: self.tokens_cached_creation,
            cost_micros: self.cost_micros,
            cost_source: self.cost_source,
            price_table: self.price_table.clone(),
            ttft_ms: self.ttft_ms,
            tps: self.tps,
            generation_ms: self.generation_ms,
            wall_ms: self.wall_ms,
            started_at: self.started_at,
            completed_at: self.completed_at,
            ts: self.ts,
            raw: self.raw.clone(),
            deduped: self.deduped,
        }
    }
}

/// Filter for ledger reads.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct UsageFilter {
    /// Inclusive lower bound on `started_at`.
    pub since: Option<DateTime<Utc>>,
    /// Exclusive upper bound on `started_at`.
    pub until: Option<DateTime<Utc>>,
    /// One thread.
    pub thread_id: Option<String>,
    /// Also match rows whose parent is [`Self::thread_id`].
    pub include_children: bool,
    /// One workspace.
    pub workspace: Option<String>,
    /// One machine.
    pub machine: Option<String>,
}

/// The test hook that pauses a merge save between its read and its writes.
type MergeSavePause = std::sync::Arc<
    std::sync::Mutex<
        Option<(
            tokio::sync::oneshot::Sender<()>,
            tokio::sync::oneshot::Receiver<()>,
        )>,
    >,
>;

/// SQLite ledger handle.
#[derive(Clone, Debug)]
pub struct MeterStore {
    pool: SqlitePool,
    /// Test-only: makes [`Self::finish_schedule`] fail, so a test can prove a
    /// delivery path survives a storage error instead of stranding the turn it
    /// was releasing.
    fail_schedule_finish: std::sync::Arc<std::sync::atomic::AtomicBool>,
    /// Test-only: makes the next N `limits` reads fail, so a test can prove the
    /// startup resync restores schedule ids without the limit history and
    /// retries the read on a later tick.
    fail_limit_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Test-only: makes the next N `schedules` reads fail, so a test can prove
    /// a daemon that stops before the startup retry keeps the parked prompt.
    fail_schedule_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Test-only: makes the next N `schedule` re-reads fail, so a test can
    /// prove a retry that cannot confirm one restored row is retried again.
    fail_schedule_queries: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Test-only: how many `limits` reads were attempted, so a test can prove
    /// the retry actually ran.
    limit_reads: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Test-only: how many schedule rows the due check decoded, so a test can
    /// prove a finished schedule costs the per-second check nothing.
    due_rows_read: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Test-only: how many usage rows were read, so a test can prove opening
    /// the ledger reads none.
    usage_rows_read: std::sync::Arc<std::sync::atomic::AtomicUsize>,
    /// Test-only: pauses the next merge save between its read and its writes
    /// (it says so on the first channel and waits on the second), so a test
    /// can record a turn on another connection in between.
    merge_save_pause: MergeSavePause,
}

/// The columns a usage row is read from. Reads name them rather than `*`:
/// SQLite re-prepares a statement whose table changed after the connection
/// read the schema (a column added by an upgrade's migration on another
/// connection), and a `*` that grew then has more columns than sqlx counted
/// when it prepared it, which panics its worker thread (WP66).
macro_rules! usage_columns {
    () => {
        "row_id, thread_id, parent_thread_id, run_id, workspace, machine, account, harness, \
         model, provider, credential, source, correlation_id, tokens_in, tokens_out, \
         tokens_cached_read, tokens_cached_creation, cost_micros, cost_source, price_table, \
         ttft_ms, tps, generation_ms, wall_ms, started_at, completed_at, ts, raw_json, deduped, \
         synced"
    };
}

/// [`usage_columns`] without `raw_json`, the provider's whole answer. Reports
/// and costs never show it, and it is most of a row's size.
macro_rules! report_columns {
    () => {
        "row_id, thread_id, parent_thread_id, run_id, workspace, machine, account, harness, \
         model, provider, credential, source, correlation_id, tokens_in, tokens_out, \
         tokens_cached_read, tokens_cached_creation, cost_micros, cost_source, price_table, \
         ttft_ms, tps, generation_ms, wall_ms, started_at, completed_at, ts, deduped, synced"
    };
}

/// The columns a resume schedule is read from (named for the reason
/// `usage_columns` gives).
macro_rules! schedule_columns {
    () => {
        "schedule_id, thread_id, scheduled_at, resume_at, attempt, state, reason, prompt, \
         failover_json, last_error, mode_ceiling, grant_json"
    };
}

/// The columns a limit record is read from (named for the reason
/// `usage_columns` gives).
macro_rules! limit_columns {
    () => {
        "record_id, thread_id, harness, account, provider, model, reset_at, message, consumed, \
         limit_units, observed_at, source"
    };
}

impl MeterStore {
    /// Opens (or creates) a ledger file.
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let path = path.as_ref();
        if let Some(parent) = path.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let options = rein_core::wal_store_options(
            SqliteConnectOptions::new()
                .filename(path)
                .create_if_missing(true)
                .foreign_keys(true),
        );
        let pool = SqlitePoolOptions::new()
            .max_connections(5)
            .connect_with(options)
            .await?;
        let store = Self::from_pool(pool).await?;
        // Refresh the planner's statistics once per open (ADR-209).
        rein_core::optimize_sqlite_on_open(&store.pool).await;
        Ok(store)
    }

    /// An in-memory ledger for tests.
    pub async fn in_memory() -> Result<Self, StoreError> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;
        Self::from_pool(pool).await
    }

    async fn from_pool(pool: SqlitePool) -> Result<Self, StoreError> {
        let store = Self {
            pool,
            fail_schedule_finish: std::sync::Arc::new(std::sync::atomic::AtomicBool::new(false)),
            fail_limit_reads: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            merge_save_pause: MergeSavePause::default(),
            fail_schedule_reads: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            fail_schedule_queries: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            limit_reads: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            due_rows_read: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
            usage_rows_read: std::sync::Arc::new(std::sync::atomic::AtomicUsize::new(0)),
        };
        store.ensure_schema().await?;
        Ok(store)
    }

    /// Makes every later [`Self::finish_schedule`] fail.
    ///
    /// Test hook: a release path that gives up when the ledger cannot record
    /// the outcome would leave a prompt with no delivery owner, so the failure
    /// path itself needs a deterministic test. Nothing in production calls
    /// this.
    #[doc(hidden)]
    pub fn fail_schedule_finish_for_tests(&self) {
        self.fail_schedule_finish
            .store(true, std::sync::atomic::Ordering::SeqCst);
    }

    /// Begins a transaction that writes, taking the write lock at once.
    ///
    /// A deferred transaction that reads first holds a snapshot; if a turn is
    /// recorded on another connection before its first write, SQLite cannot
    /// upgrade that snapshot and the save fails with "database is locked"
    /// (`SQLITE_BUSY_SNAPSHOT`). `BEGIN IMMEDIATE` waits for the lock instead,
    /// so a settings save never loses to a turn being recorded.
    async fn begin_write(&self) -> Result<sqlx::Transaction<'static, sqlx::Sqlite>, StoreError> {
        Ok(self.pool.begin_with("BEGIN IMMEDIATE").await?)
    }

    /// Pauses the next merge save after its read until `go` answers, saying so
    /// on `read`.
    ///
    /// Test hook: proves a turn recorded on another connection between the
    /// read and the writes does not make the save fail. Nothing in production
    /// calls this.
    #[doc(hidden)]
    pub fn pause_next_merge_save_for_tests(
        &self,
        read: tokio::sync::oneshot::Sender<()>,
        go: tokio::sync::oneshot::Receiver<()>,
    ) {
        *self
            .merge_save_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner()) = Some((read, go));
    }

    /// Makes the next `count` [`Self::limits`] reads fail.
    ///
    /// Test hook: the startup resync must restore schedule ids even when the
    /// limit history cannot be read, and retry the read on later ticks.
    /// Nothing in production calls this.
    #[doc(hidden)]
    pub fn fail_next_limit_reads_for_tests(&self, count: usize) {
        self.fail_limit_reads
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// How many usage rows this ledger has read.
    ///
    /// Test hook: opening the hub must not read the whole ledger. Nothing in
    /// production calls this.
    #[doc(hidden)]
    pub fn usage_rows_read_for_tests(&self) -> usize {
        self.usage_rows_read
            .load(std::sync::atomic::Ordering::SeqCst)
    }

    /// How many [`Self::limits`] reads were attempted.
    ///
    /// Test hook paired with [`Self::fail_next_limit_reads_for_tests`].
    #[doc(hidden)]
    pub fn limit_reads_for_tests(&self) -> usize {
        self.limit_reads.load(std::sync::atomic::Ordering::SeqCst)
    }

    /// Makes the next `count` [`Self::schedules`] reads fail.
    ///
    /// Test hook: a startup resync that cannot read the ledger leaves the
    /// restored pause unresolved, and a shutdown in that window must not
    /// settle the prompt the ledger will still fire for. Nothing in production
    /// calls this.
    #[doc(hidden)]
    pub fn fail_next_schedule_reads_for_tests(&self, count: usize) {
        self.fail_schedule_reads
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// Makes the next `count` [`Self::schedule`] re-reads fail.
    ///
    /// Test hook: a resync that read the schedule list and the limit history
    /// but cannot confirm one restored row has not attached that row's pause,
    /// so the ticker must retry the whole pass. Nothing in production calls
    /// this.
    #[doc(hidden)]
    pub fn fail_next_schedule_queries_for_tests(&self, count: usize) {
        self.fail_schedule_queries
            .store(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// Adds a column to an existing database created before it existed.
    async fn ensure_column(
        &self,
        table: &str,
        column: &str,
        definition: &str,
    ) -> Result<(), StoreError> {
        let existing: Vec<String> = sqlx::query(&format!("PRAGMA table_info({table})"))
            .fetch_all(&self.pool)
            .await?
            .iter()
            .filter_map(|row| row.try_get::<String, _>("name").ok())
            .collect();
        if existing.iter().any(|name| name == column) {
            return Ok(());
        }
        sqlx::query(&format!(
            "ALTER TABLE {table} ADD COLUMN {column} {definition}"
        ))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    async fn ensure_schema(&self) -> Result<(), StoreError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS meter_usage (
                row_id                 TEXT PRIMARY KEY,
                thread_id              TEXT,
                parent_thread_id       TEXT,
                run_id                 TEXT,
                workspace              TEXT,
                machine                TEXT,
                account                TEXT,
                harness                TEXT,
                model                  TEXT,
                provider               TEXT,
                credential             TEXT,
                source                 TEXT NOT NULL,
                correlation_id         TEXT,
                tokens_in              INTEGER NOT NULL DEFAULT 0,
                tokens_out             INTEGER NOT NULL DEFAULT 0,
                tokens_cached_read     INTEGER NOT NULL DEFAULT 0,
                tokens_cached_creation INTEGER NOT NULL DEFAULT 0,
                cost_micros            INTEGER NOT NULL DEFAULT 0,
                cost_source            TEXT NOT NULL DEFAULT 'unknown',
                price_table            TEXT,
                ttft_ms                INTEGER,
                tps                    REAL,
                generation_ms          INTEGER NOT NULL DEFAULT 0,
                wall_ms                INTEGER NOT NULL DEFAULT 0,
                started_at             TEXT NOT NULL,
                completed_at           TEXT NOT NULL,
                ts                     TEXT NOT NULL,
                raw_json               TEXT,
                deduped                INTEGER NOT NULL DEFAULT 0,
                synced                 INTEGER NOT NULL DEFAULT 0,
                synced_at              TEXT
            )",
        )
        .execute(&self.pool)
        .await?;
        self.ensure_column("meter_usage", "parent_thread_id", "TEXT")
            .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS meter_usage_thread_idx
             ON meter_usage (thread_id, started_at)",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS meter_usage_parent_idx
             ON meter_usage (parent_thread_id, started_at)",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS meter_usage_workspace_idx
             ON meter_usage (workspace, started_at)",
        )
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS meter_usage_synced_idx
             ON meter_usage (synced, completed_at)",
        )
        .execute(&self.pool)
        .await?;
        // A dated report across every thread (the dashboard's ranges) reads
        // only its range instead of the whole ledger.
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS meter_usage_started_idx
             ON meter_usage (started_at)",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS meter_limits (
                record_id   TEXT PRIMARY KEY,
                thread_id   TEXT,
                harness     TEXT,
                account     TEXT,
                provider    TEXT,
                model       TEXT,
                reset_at    TEXT,
                message     TEXT,
                consumed    INTEGER,
                limit_units INTEGER,
                observed_at TEXT NOT NULL,
                source      TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        sqlx::query(
            "CREATE TABLE IF NOT EXISTS meter_schedules (
                schedule_id   TEXT PRIMARY KEY,
                thread_id     TEXT NOT NULL UNIQUE,
                scheduled_at  TEXT NOT NULL,
                resume_at     TEXT NOT NULL,
                attempt       INTEGER NOT NULL,
                state         TEXT NOT NULL,
                reason        TEXT NOT NULL,
                prompt        TEXT NOT NULL,
                failover_json TEXT,
                last_error    TEXT,
                mode_ceiling  TEXT,
                grant_json    TEXT
            )",
        )
        .execute(&self.pool)
        .await?;
        // The due check runs every second and only ever wants the live rows;
        // fired and cancelled ones accumulate, so it must not walk them.
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS meter_schedules_due_idx
             ON meter_schedules (state, resume_at)",
        )
        .execute(&self.pool)
        .await?;
        // A database created before the ceiling was part of the schedule: a
        // resume armed by the old build has no ceiling, which is exactly the
        // state that build left behind.
        self.ensure_column("meter_schedules", "mode_ceiling", "TEXT")
            .await?;
        // The grant that asked for the paused turn. A row armed before this
        // column existed names no grant, so its resume runs as that build's did.
        self.ensure_column("meter_schedules", "grant_json", "TEXT")
            .await?;
        // Prices the person set, one row per exact model id. Rates are
        // millionths of a dollar per million tokens; a NULL cache rate costs
        // what plain input costs.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS meter_price_overrides (
                model             TEXT PRIMARY KEY,
                input_per_million INTEGER NOT NULL,
                output_per_million INTEGER NOT NULL,
                cache_read_per_million INTEGER,
                cache_write_per_million INTEGER,
                updated_at        TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;
        // Models whose new price the threads' own cost figures have not taken
        // in yet. Written with the prices, cleared once every thread is done,
        // so a daemon that stops in between finishes the work when it starts.
        sqlx::query("CREATE TABLE IF NOT EXISTS meter_price_pending (model TEXT PRIMARY KEY)")
            .execute(&self.pool)
            .await?;
        // Models the person hid from the Usage page's model lists, one row per
        // exact model id. Only the view reads it: totals still count them.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS meter_hidden_models (
                model     TEXT PRIMARY KEY,
                hidden_at TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;
        // The hide that last named each hidden model, so an Undo shows a model
        // only while that hide is still the last word on it. NULL: hidden by a
        // build that kept no mark, which no Undo can name.
        self.ensure_column("meter_hidden_models", "mark", "TEXT")
            .await?;
        // Models merged into one row of the Usage page's "By model" list: every
        // member id to its row's name, a member whose id is the name included.
        // Only the view reads it: totals and prices stay per exact model id.
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS meter_model_merges (
                model       TEXT PRIMARY KEY,
                merged_into TEXT NOT NULL,
                merged_at   TEXT NOT NULL
            )",
        )
        .execute(&self.pool)
        .await?;

        Ok(())
    }

    /// Models whose price changed and whose threads still show the old cost.
    pub async fn pending_reprice(&self) -> Result<std::collections::BTreeSet<String>, StoreError> {
        let rows = sqlx::query("SELECT model FROM meter_price_pending")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("model").map_err(StoreError::from))
            .collect()
    }

    /// Marks these models' threads as showing the new cost.
    pub async fn clear_pending_reprice(
        &self,
        models: &std::collections::BTreeSet<String>,
    ) -> Result<(), StoreError> {
        let mut transaction = self.pool.begin().await?;
        for model in models {
            sqlx::query("DELETE FROM meter_price_pending WHERE model = ?")
                .bind(model)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Every custom model price, by model id.
    pub async fn price_overrides(
        &self,
    ) -> Result<std::collections::BTreeMap<String, rein_protocol::ModelPriceOverride>, StoreError>
    {
        let rows = sqlx::query(
            "SELECT model, input_per_million, output_per_million, cache_read_per_million, \
             cache_write_per_million FROM meter_price_overrides",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut prices = std::collections::BTreeMap::new();
        for row in rows {
            let rate = |column: &str| -> Result<u64, StoreError> {
                let value: i64 = row.try_get(column)?;
                u64::try_from(value)
                    .map_err(|_| StoreError::Data(format!("negative price in {column}")))
            };
            let optional = |column: &str| -> Result<Option<u64>, StoreError> {
                let value: Option<i64> = row.try_get(column)?;
                value
                    .map(|value| {
                        u64::try_from(value)
                            .map_err(|_| StoreError::Data(format!("negative price in {column}")))
                    })
                    .transpose()
            };
            prices.insert(
                row.try_get::<String, _>("model")?,
                rein_protocol::ModelPriceOverride {
                    input_per_million: rate("input_per_million")?,
                    output_per_million: rate("output_per_million")?,
                    cache_read_per_million: optional("cache_read_per_million")?,
                    cache_write_per_million: optional("cache_write_per_million")?,
                },
            );
        }
        Ok(prices)
    }

    /// Sets or clears custom prices in one transaction.
    pub async fn set_price_overrides(
        &self,
        changes: &std::collections::BTreeMap<String, Option<rein_protocol::ModelPriceOverride>>,
    ) -> Result<(), StoreError> {
        let mut transaction = self.begin_write().await?;
        let now = Utc::now().to_rfc3339();
        for (model, price) in changes {
            sqlx::query("INSERT OR IGNORE INTO meter_price_pending (model) VALUES (?)")
                .bind(model)
                .execute(&mut *transaction)
                .await?;
            match price {
                Some(price) => {
                    let rate = |value: u64| {
                        i64::try_from(value)
                            .map_err(|_| StoreError::Data("a price is too large".into()))
                    };
                    sqlx::query(
                        "INSERT INTO meter_price_overrides
                             (model, input_per_million, output_per_million,
                              cache_read_per_million, cache_write_per_million, updated_at)
                         VALUES (?, ?, ?, ?, ?, ?)
                         ON CONFLICT(model) DO UPDATE SET
                             input_per_million = excluded.input_per_million,
                             output_per_million = excluded.output_per_million,
                             cache_read_per_million = excluded.cache_read_per_million,
                             cache_write_per_million = excluded.cache_write_per_million,
                             updated_at = excluded.updated_at",
                    )
                    .bind(model)
                    .bind(rate(price.input_per_million)?)
                    .bind(rate(price.output_per_million)?)
                    .bind(price.cache_read_per_million.map(rate).transpose()?)
                    .bind(price.cache_write_per_million.map(rate).transpose()?)
                    .bind(&now)
                    .execute(&mut *transaction)
                    .await?;
                }
                None => {
                    sqlx::query("DELETE FROM meter_price_overrides WHERE model = ?")
                        .bind(model)
                        .execute(&mut *transaction)
                        .await?;
                }
            }
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Models hidden from the Usage page's model lists.
    pub async fn hidden_models(&self) -> Result<std::collections::BTreeSet<String>, StoreError> {
        let rows = sqlx::query("SELECT model FROM meter_hidden_models")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("model").map_err(StoreError::from))
            .collect()
    }

    /// Each named model's hide mark: the mark of the hide that last named it,
    /// `None` when it is not hidden or was hidden without one.
    pub async fn hidden_marks(
        &self,
        models: impl IntoIterator<Item = &String>,
    ) -> Result<std::collections::BTreeMap<String, Option<String>>, StoreError> {
        let mut marks = std::collections::BTreeMap::new();
        for model in models {
            let mark: Option<Option<String>> =
                sqlx::query_scalar("SELECT mark FROM meter_hidden_models WHERE model = ?")
                    .bind(model)
                    .fetch_optional(&self.pool)
                    .await?;
            marks.insert(model.clone(), mark.flatten());
        }
        Ok(marks)
    }

    /// Hides (`true`) or shows (`false`) models in one transaction. Every
    /// model it hides, one already hidden included, takes `mark`, so an Undo
    /// of an earlier hide of it no longer applies. Returns the models whose
    /// setting actually changed (one already hidden is not).
    pub async fn set_hidden_models(
        &self,
        changes: &std::collections::BTreeMap<String, bool>,
        mark: &str,
    ) -> Result<std::collections::BTreeSet<String>, StoreError> {
        let mut transaction = self.begin_write().await?;
        let now = Utc::now().to_rfc3339();
        let mut changed = std::collections::BTreeSet::new();
        for (model, hidden) in changes {
            if *hidden {
                let was_hidden = sqlx::query("SELECT 1 FROM meter_hidden_models WHERE model = ?")
                    .bind(model)
                    .fetch_optional(&mut *transaction)
                    .await?
                    .is_some();
                sqlx::query(
                    "INSERT INTO meter_hidden_models (model, hidden_at, mark) VALUES (?, ?, ?)
                     ON CONFLICT(model) DO UPDATE SET mark = excluded.mark",
                )
                .bind(model)
                .bind(&now)
                .bind(mark)
                .execute(&mut *transaction)
                .await?;
                if !was_hidden {
                    changed.insert(model.clone());
                }
            } else {
                let result = sqlx::query("DELETE FROM meter_hidden_models WHERE model = ?")
                    .bind(model)
                    .execute(&mut *transaction)
                    .await?;
                if result.rows_affected() > 0 {
                    changed.insert(model.clone());
                }
            }
        }
        transaction.commit().await?;
        Ok(changed)
    }

    /// Models merged into one row of the Usage page's model list: each member
    /// id to its row's name.
    pub async fn model_merges(
        &self,
    ) -> Result<std::collections::BTreeMap<String, String>, StoreError> {
        let rows = sqlx::query("SELECT model, merged_into FROM meter_model_merges")
            .fetch_all(&self.pool)
            .await?;
        rows.iter()
            .map(|row| {
                Ok((
                    row.try_get::<String, _>("model")?,
                    row.try_get::<String, _>("merged_into")?,
                ))
            })
            .collect()
    }

    /// Replaces every model merge with `merges` in one transaction. A member
    /// that stays in the same row keeps the time it joined it.
    pub async fn replace_model_merges(
        &self,
        merges: &std::collections::BTreeMap<String, String>,
    ) -> Result<(), StoreError> {
        let mut transaction = self.begin_write().await?;
        let now = Utc::now().to_rfc3339();
        let current = sqlx::query("SELECT model FROM meter_model_merges")
            .fetch_all(&mut *transaction)
            .await?;
        let pause = self
            .merge_save_pause
            .lock()
            .unwrap_or_else(|poisoned| poisoned.into_inner())
            .take();
        if let Some((read, go)) = pause {
            let _ = read.send(());
            let _ = go.await;
        }
        for row in current {
            let model: String = row.try_get("model")?;
            if !merges.contains_key(&model) {
                sqlx::query("DELETE FROM meter_model_merges WHERE model = ?")
                    .bind(&model)
                    .execute(&mut *transaction)
                    .await?;
            }
        }
        for (model, merged_into) in merges {
            sqlx::query(
                "INSERT INTO meter_model_merges (model, merged_into, merged_at) VALUES (?, ?, ?)
                 ON CONFLICT(model) DO UPDATE SET
                     merged_into = excluded.merged_into,
                     merged_at = excluded.merged_at
                 WHERE meter_model_merges.merged_into != excluded.merged_into",
            )
            .bind(model)
            .bind(merged_into)
            .bind(&now)
            .execute(&mut *transaction)
            .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Threads with at least one row for one of `models`, sorted.
    pub async fn threads_using_models(
        &self,
        models: &std::collections::BTreeSet<String>,
    ) -> Result<Vec<String>, StoreError> {
        let mut threads = std::collections::BTreeSet::new();
        for model in models {
            let rows = sqlx::query(
                "SELECT DISTINCT thread_id FROM meter_usage
                 WHERE model = ? AND thread_id IS NOT NULL",
            )
            .bind(model)
            .fetch_all(&self.pool)
            .await?;
            for row in rows {
                threads.insert(row.try_get::<String, _>("thread_id")?);
            }
        }
        Ok(threads.into_iter().collect())
    }

    /// Every model id the ledger has a row for, sorted.
    pub async fn models(&self) -> Result<Vec<String>, StoreError> {
        let rows = sqlx::query(
            "SELECT DISTINCT model FROM meter_usage
             WHERE model IS NOT NULL AND model != '' ORDER BY model",
        )
        .fetch_all(&self.pool)
        .await?;
        rows.iter()
            .map(|row| row.try_get::<String, _>("model").map_err(StoreError::from))
            .collect()
    }

    /// Inserts a row, ignoring an exact retry by `row_id`.
    ///
    /// Returns `true` when a row was actually written.
    pub async fn insert_row(&self, row: &UsageRow) -> Result<bool, StoreError> {
        let deduped = if row.source == UsageProvenance::ProxyReported {
            self.proxy_is_deduped(row).await? || row.deduped
        } else {
            row.deduped
        };
        let result = sqlx::query(
            "INSERT OR IGNORE INTO meter_usage
             (row_id, thread_id, parent_thread_id, run_id, workspace, machine, account, harness,
              model, provider, credential, source, correlation_id, tokens_in, tokens_out,
              tokens_cached_read, tokens_cached_creation, cost_micros, cost_source, price_table,
              ttft_ms, tps, generation_ms, wall_ms, started_at, completed_at, ts, raw_json,
              deduped, synced)
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(&row.row_id)
        .bind(&row.thread_id)
        .bind(&row.parent_thread_id)
        .bind(&row.run_id)
        .bind(&row.workspace)
        .bind(&row.machine)
        .bind(&row.account)
        .bind(&row.harness)
        .bind(&row.model)
        .bind(&row.provider)
        .bind(&row.credential)
        .bind(provenance_str(row.source))
        .bind(&row.correlation_id)
        .bind(row.tokens_in as i64)
        .bind(row.tokens_out as i64)
        .bind(row.tokens_cached_read as i64)
        .bind(row.tokens_cached_creation as i64)
        .bind(row.cost_micros as i64)
        .bind(cost_source_str(row.cost_source))
        .bind(&row.price_table)
        .bind(row.ttft_ms.map(|value| value as i64))
        .bind(row.tps)
        .bind(row.generation_ms as i64)
        .bind(row.wall_ms as i64)
        .bind(row.started_at.to_rfc3339())
        .bind(row.completed_at.to_rfc3339())
        .bind(row.ts.to_rfc3339())
        .bind(row.raw.as_ref().map(serde_json::to_string).transpose()?)
        .bind(i64::from(deduped))
        .bind(i64::from(row.synced))
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() > 0)
    }

    /// Whether a proxy report is already covered by a self-metered row.
    ///
    /// The documented rule is `(thread_id, run_id)` or `correlation_id`. A
    /// third guard — same provider/model inside two minutes — keeps a proxy
    /// report from double-counting a turn rein already observed when the proxy
    /// cannot echo a per-request id.
    async fn proxy_is_deduped(&self, row: &UsageRow) -> Result<bool, StoreError> {
        let since = row.completed_at - chrono::Duration::seconds(120);
        let until = row.completed_at + chrono::Duration::seconds(120);
        let count: i64 = sqlx::query_scalar(
            "SELECT COUNT(*) FROM meter_usage
             WHERE source = 'self_metered'
               AND (
                    (thread_id IS NOT NULL AND thread_id = ? AND run_id IS NOT NULL AND run_id = ?)
                 OR (correlation_id IS NOT NULL AND correlation_id = ?)
                 OR (provider IS NOT NULL AND provider = ? AND model IS NOT NULL AND model = ?
                     AND completed_at BETWEEN ? AND ?)
               )",
        )
        .bind(&row.thread_id)
        .bind(&row.run_id)
        .bind(&row.correlation_id)
        .bind(&row.provider)
        .bind(&row.model)
        .bind(since.to_rfc3339())
        .bind(until.to_rfc3339())
        .fetch_one(&self.pool)
        .await?;
        Ok(count > 0)
    }

    /// Reads rows matching a filter, oldest first, without their raw
    /// provider payload (`raw` is `None`): what reports and costs need.
    pub async fn rows(&self, filter: &UsageFilter) -> Result<Vec<UsageRow>, StoreError> {
        let (sql, binds) = rows_sql(filter);
        let mut query = sqlx::query(&sql);
        for value in binds {
            query = query.bind(value);
        }
        let rows = query.fetch_all(&self.pool).await?;
        self.count_usage_rows(rows.len());
        rows.iter().map(report_row_from_sql).collect()
    }

    /// Every row with its raw payload, oldest first (tests and sync
    /// bootstrap).
    pub async fn all_rows(&self) -> Result<Vec<UsageRow>, StoreError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            usage_columns!(),
            " FROM meter_usage ORDER BY started_at ASC",
        ))
        .fetch_all(&self.pool)
        .await?;
        self.count_usage_rows(rows.len());
        rows.iter().map(row_from_sql).collect()
    }

    /// Input and output tokens of one thread's own counted turns: every
    /// self-metered row, and proxy reports not already covered by one (the
    /// rule [`crate::report::counted_rows`] applies). Summed in SQLite, so a
    /// budget check reads two numbers, not the thread's rows.
    pub async fn thread_tokens(&self, thread_id: &str) -> Result<u64, StoreError> {
        let total: i64 = sqlx::query_scalar(
            "SELECT COALESCE(SUM(MAX(tokens_in, 0) + MAX(tokens_out, 0)), 0)
             FROM meter_usage
             WHERE thread_id = ?
               AND (source IN ('self_metered', 'self')
                    OR (source IN ('proxy_reported', 'proxy') AND deduped = 0))",
        )
        .bind(thread_id)
        .fetch_one(&self.pool)
        .await?;
        Ok(total.max(0) as u64)
    }

    fn count_usage_rows(&self, count: usize) {
        self.usage_rows_read
            .fetch_add(count, std::sync::atomic::Ordering::SeqCst);
    }

    /// Rows rein-connect has not accepted yet.
    pub async fn unsynced(&self, limit: u32) -> Result<Vec<UsageRow>, StoreError> {
        let rows = sqlx::query(concat!(
            "SELECT ",
            usage_columns!(),
            " FROM meter_usage WHERE synced = 0
             ORDER BY completed_at ASC LIMIT ?",
        ))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        self.count_usage_rows(rows.len());
        rows.iter().map(row_from_sql).collect()
    }

    /// Marks rows accepted by connect.
    pub async fn mark_synced(&self, row_ids: &[String]) -> Result<(), StoreError> {
        if row_ids.is_empty() {
            return Ok(());
        }
        let unique: HashSet<&String> = row_ids.iter().collect();
        let mut transaction = self.pool.begin().await?;
        let now = Utc::now().to_rfc3339();
        for row_id in unique {
            sqlx::query("UPDATE meter_usage SET synced = 1, synced_at = ? WHERE row_id = ?")
                .bind(&now)
                .bind(row_id)
                .execute(&mut *transaction)
                .await?;
        }
        transaction.commit().await?;
        Ok(())
    }

    /// Appends a limit observation.
    pub async fn insert_limit(&self, record: &LimitRecord) -> Result<(), StoreError> {
        sqlx::query(
            "INSERT OR IGNORE INTO meter_limits
             (record_id, thread_id, harness, account, provider, model, reset_at, message,
              consumed, limit_units, observed_at, source)
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?)",
        )
        .bind(&record.record_id)
        .bind(record.thread_id.as_ref().map(ThreadId::as_str))
        .bind(record.harness.map(|kind| kind.slug()))
        .bind(&record.account)
        .bind(&record.provider)
        .bind(&record.model)
        .bind(record.reset_at.map(|value| value.to_rfc3339()))
        .bind(&record.message)
        .bind(record.consumed.map(|value| value as i64))
        .bind(record.limit.map(|value| value as i64))
        .bind(record.observed_at.to_rfc3339())
        .bind(limit_source_str(record.source))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Newest limit observations first.
    pub async fn limits(&self, limit: u32) -> Result<Vec<LimitRecord>, StoreError> {
        self.limit_reads
            .fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        if self
            .fail_limit_reads
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
        {
            self.fail_limit_reads
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            return Err(StoreError::Data("injected limit read failure".to_owned()));
        }
        let rows = sqlx::query(concat!(
            "SELECT ",
            limit_columns!(),
            " FROM meter_limits ORDER BY observed_at DESC LIMIT ?"
        ))
        .bind(i64::from(limit))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(limit_from_sql).collect()
    }

    /// Inserts or replaces the schedule for one thread.
    pub async fn upsert_schedule(&self, schedule: &ResumeSchedule) -> Result<(), StoreError> {
        let failover = schedule
            .failover
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        sqlx::query(
            "INSERT INTO meter_schedules
             (schedule_id, thread_id, scheduled_at, resume_at, attempt, state, reason, prompt,
              failover_json, last_error, mode_ceiling, grant_json)
             VALUES (?,?,?,?,?,?,?,?,?,?,?,?)
             ON CONFLICT(thread_id) DO UPDATE SET
                schedule_id = excluded.schedule_id,
                scheduled_at = excluded.scheduled_at,
                resume_at = excluded.resume_at,
                attempt = excluded.attempt,
                state = excluded.state,
                reason = excluded.reason,
                prompt = excluded.prompt,
                failover_json = excluded.failover_json,
                last_error = excluded.last_error,
                mode_ceiling = excluded.mode_ceiling,
                grant_json = excluded.grant_json",
        )
        .bind(&schedule.schedule_id)
        .bind(schedule.thread_id.as_str())
        .bind(schedule.scheduled_at.to_rfc3339())
        .bind(schedule.resume_at.to_rfc3339())
        .bind(i64::from(schedule.attempt))
        .bind(state_str(schedule.state))
        .bind(&schedule.reason)
        .bind(&schedule.prompt)
        .bind(failover)
        .bind(&schedule.last_error)
        .bind(ceiling_json(schedule.mode_ceiling.as_ref())?)
        .bind(
            schedule
                .grant
                .as_ref()
                .map(serde_json::to_string)
                .transpose()?,
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Cancels one thread's schedule if it has not fired yet.
    ///
    /// Cancellation and the fire claim are both single conditional updates, so
    /// exactly one of them wins an attempt: a resume that already claimed the
    /// row cannot be cancelled out from under its turn, and a cancelled or
    /// superseded row can never be claimed.
    pub async fn cancel_schedule(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Option<ResumeSchedule>, StoreError> {
        let row = sqlx::query(concat!(
            "UPDATE meter_schedules SET state = ?
             WHERE thread_id = ? AND state IN (?, ?)
             RETURNING ",
            schedule_columns!()
        ))
        .bind(state_str(ResumeState::Cancelled))
        .bind(thread_id.as_str())
        .bind(state_str(ResumeState::Scheduled))
        .bind(state_str(ResumeState::Waiting))
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(schedule_from_sql).transpose()
    }

    /// Claims one schedule attempt for firing.
    ///
    /// Returns `true` only for the caller that moved this exact attempt from
    /// `Scheduled`/`Waiting` to `Fired`. A retry of the same attempt, a newer
    /// attempt (which replaced the row) and a concurrent cancellation all see
    /// `false` and must not start a turn.
    pub async fn claim_schedule(
        &self,
        schedule_id: &str,
        attempt: u32,
    ) -> Result<bool, StoreError> {
        let result = sqlx::query(
            "UPDATE meter_schedules SET state = ?, last_error = NULL
             WHERE schedule_id = ? AND attempt = ? AND state IN (?, ?)",
        )
        .bind(state_str(ResumeState::Fired))
        .bind(schedule_id)
        .bind(i64::from(attempt))
        .bind(state_str(ResumeState::Scheduled))
        .bind(state_str(ResumeState::Waiting))
        .execute(&self.pool)
        .await?;
        Ok(result.rows_affected() == 1)
    }

    /// Records the outcome of one attempt, unless it was cancelled or
    /// superseded by a newer attempt.
    ///
    /// Returns the stored row, or `None` when this attempt no longer owns the
    /// schedule. Callers must not broadcast a `None` outcome as if it landed:
    /// the ledger already reflects whichever row won.
    pub async fn finish_schedule(
        &self,
        schedule: &ResumeSchedule,
        state: ResumeState,
        error: Option<&str>,
    ) -> Result<Option<ResumeSchedule>, StoreError> {
        if self
            .fail_schedule_finish
            .load(std::sync::atomic::Ordering::SeqCst)
        {
            return Err(StoreError::Data(
                "injected schedule write failure".to_owned(),
            ));
        }
        let failover = schedule
            .failover
            .as_ref()
            .map(serde_json::to_string)
            .transpose()?;
        let row = sqlx::query(concat!(
            "UPDATE meter_schedules SET state = ?, last_error = ?, failover_json = ?
             WHERE schedule_id = ? AND attempt = ? AND state <> ?
             RETURNING ",
            schedule_columns!()
        ))
        .bind(state_str(state))
        .bind(error)
        .bind(failover)
        .bind(&schedule.schedule_id)
        .bind(i64::from(schedule.attempt))
        .bind(state_str(ResumeState::Cancelled))
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(schedule_from_sql).transpose()
    }

    /// Every schedule, soonest first.
    pub async fn schedules(&self) -> Result<Vec<ResumeSchedule>, StoreError> {
        self.injected_schedule_read_failure()?;
        let rows = sqlx::query(concat!(
            "SELECT ",
            schedule_columns!(),
            " FROM meter_schedules ORDER BY resume_at ASC"
        ))
        .fetch_all(&self.pool)
        .await?;
        rows.iter().map(schedule_from_sql).collect()
    }

    /// The failure a test asked the next schedule read to report, if any.
    fn injected_schedule_read_failure(&self) -> Result<(), StoreError> {
        if self
            .fail_schedule_reads
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
        {
            self.fail_schedule_reads
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            return Err(StoreError::Data(
                "injected schedule read failure".to_owned(),
            ));
        }
        Ok(())
    }

    /// One schedule by its ledger id, if the row still exists.
    ///
    /// The startup resync re-checks a schedule it snapshotted before taking a
    /// record lock: the person can cancel it in that window, and binding a
    /// cancelled row to a restored prompt would leave the prompt waiting for a
    /// fire that can never happen.
    pub async fn schedule(&self, schedule_id: &str) -> Result<Option<ResumeSchedule>, StoreError> {
        if self
            .fail_schedule_queries
            .load(std::sync::atomic::Ordering::SeqCst)
            > 0
        {
            self.fail_schedule_queries
                .fetch_sub(1, std::sync::atomic::Ordering::SeqCst);
            return Err(StoreError::Data(
                "injected schedule query failure".to_owned(),
            ));
        }
        let row = sqlx::query(concat!(
            "SELECT ",
            schedule_columns!(),
            " FROM meter_schedules WHERE schedule_id = ?"
        ))
        .bind(schedule_id)
        .fetch_optional(&self.pool)
        .await?;
        row.as_ref().map(schedule_from_sql).transpose()
    }

    /// Schedules due at `now`, soonest first.
    ///
    /// Runs every second, so only live rows are read: the index on state
    /// skips every fired and cancelled schedule. The time is compared after
    /// decoding, exactly as before, so a stored time in any spelling counts.
    pub async fn due_schedules(
        &self,
        now: DateTime<Utc>,
    ) -> Result<Vec<ResumeSchedule>, StoreError> {
        Ok(self
            .live_schedules()
            .await?
            .into_iter()
            .filter(|schedule| schedule.resume_at <= now)
            .collect())
    }

    /// Everything a restart must reattach, including future resets.
    /// A due check applies its clock after this indexed state filter.
    pub(crate) async fn live_schedules(&self) -> Result<Vec<ResumeSchedule>, StoreError> {
        self.injected_schedule_read_failure()?;
        let rows = sqlx::query(concat!(
            "SELECT ",
            schedule_columns!(),
            " FROM meter_schedules WHERE state IN (?, ?) ORDER BY resume_at ASC"
        ))
        .bind(state_str(ResumeState::Scheduled))
        .bind(state_str(ResumeState::Waiting))
        .fetch_all(&self.pool)
        .await?;
        self.due_rows_read
            .fetch_add(rows.len(), std::sync::atomic::Ordering::Relaxed);
        rows.iter().map(schedule_from_sql).collect()
    }

    /// Removes one thread's schedule.
    pub async fn delete_schedule(&self, thread_id: &ThreadId) -> Result<(), StoreError> {
        sqlx::query("DELETE FROM meter_schedules WHERE thread_id = ?")
            .bind(thread_id.as_str())
            .execute(&self.pool)
            .await?;
        Ok(())
    }
}

/// The statement [`MeterStore::rows`] runs, and its values in order.
///
/// Only the filters that are set become conditions. SQLite plans a statement
/// before its values are bound, so an optional condition written as
/// `? IS NULL OR started_at >= ?` can never seek an index: a dated or scoped
/// report would read the whole ledger. A plain `started_at >= ?` or
/// `thread_id = ?` uses `meter_usage_started_idx` or the scoped
/// `(…, started_at)` indexes.
fn rows_sql(filter: &UsageFilter) -> (String, Vec<String>) {
    let mut conditions: Vec<&str> = Vec::new();
    let mut binds = Vec::new();
    if let Some(thread_id) = &filter.thread_id {
        if filter.include_children {
            conditions.push("(thread_id = ? OR parent_thread_id = ?)");
            binds.push(thread_id.clone());
        } else {
            conditions.push("thread_id = ?");
        }
        binds.push(thread_id.clone());
    }
    if let Some(workspace) = &filter.workspace {
        conditions.push("workspace = ?");
        binds.push(workspace.clone());
    }
    if let Some(machine) = &filter.machine {
        conditions.push("machine = ?");
        binds.push(machine.clone());
    }
    if let Some(since) = filter.since {
        conditions.push("started_at >= ?");
        binds.push(since.to_rfc3339());
    }
    if let Some(until) = filter.until {
        conditions.push("started_at < ?");
        binds.push(until.to_rfc3339());
    }
    let mut sql = String::from(concat!("SELECT ", report_columns!(), " FROM meter_usage"));
    if !conditions.is_empty() {
        sql.push_str(" WHERE ");
        sql.push_str(&conditions.join(" AND "));
    }
    sql.push_str(" ORDER BY started_at ASC");
    (sql, binds)
}

/// A row read with [`usage_columns`], raw payload included.
fn row_from_sql(row: &sqlx::sqlite::SqliteRow) -> Result<UsageRow, StoreError> {
    let mut usage = report_row_from_sql(row)?;
    usage.raw = row
        .try_get::<Option<String>, _>("raw_json")?
        .map(|json| serde_json::from_str(&json))
        .transpose()?;
    Ok(usage)
}

/// A row read with [`report_columns`]: everything but the raw payload.
fn report_row_from_sql(row: &sqlx::sqlite::SqliteRow) -> Result<UsageRow, StoreError> {
    Ok(UsageRow {
        row_id: row.try_get("row_id")?,
        thread_id: row.try_get("thread_id")?,
        parent_thread_id: row.try_get("parent_thread_id")?,
        run_id: row.try_get("run_id")?,
        workspace: row.try_get("workspace")?,
        machine: row.try_get("machine")?,
        account: row.try_get("account")?,
        harness: row.try_get("harness")?,
        model: row.try_get("model")?,
        provider: row.try_get("provider")?,
        credential: row.try_get("credential")?,
        source: parse_provenance(&row.try_get::<String, _>("source")?)?,
        correlation_id: row.try_get("correlation_id")?,
        tokens_in: row.try_get::<i64, _>("tokens_in")?.max(0) as u64,
        tokens_out: row.try_get::<i64, _>("tokens_out")?.max(0) as u64,
        tokens_cached_read: row.try_get::<i64, _>("tokens_cached_read")?.max(0) as u64,
        tokens_cached_creation: row.try_get::<i64, _>("tokens_cached_creation")?.max(0) as u64,
        cost_micros: row.try_get::<i64, _>("cost_micros")?.max(0) as u64,
        cost_source: parse_cost_source(&row.try_get::<String, _>("cost_source")?)?,
        price_table: row.try_get("price_table")?,
        ttft_ms: row
            .try_get::<Option<i64>, _>("ttft_ms")?
            .map(|value| value.max(0) as u64),
        tps: row.try_get("tps")?,
        generation_ms: row.try_get::<i64, _>("generation_ms")?.max(0) as u64,
        wall_ms: row.try_get::<i64, _>("wall_ms")?.max(0) as u64,
        started_at: parse_time(&row.try_get::<String, _>("started_at")?)?,
        completed_at: parse_time(&row.try_get::<String, _>("completed_at")?)?,
        ts: parse_time(&row.try_get::<String, _>("ts")?)?,
        raw: None,
        deduped: row.try_get::<i64, _>("deduped")? != 0,
        synced: row.try_get::<i64, _>("synced")? != 0,
    })
}

fn limit_from_sql(row: &sqlx::sqlite::SqliteRow) -> Result<LimitRecord, StoreError> {
    Ok(LimitRecord {
        record_id: row.try_get("record_id")?,
        thread_id: row
            .try_get::<Option<String>, _>("thread_id")?
            .map(ThreadId::new),
        harness: row
            .try_get::<Option<String>, _>("harness")?
            .and_then(|slug| harness_from_slug(&slug)),
        account: row.try_get("account")?,
        provider: row.try_get("provider")?,
        model: row.try_get("model")?,
        reset_at: row
            .try_get::<Option<String>, _>("reset_at")?
            .map(|value| parse_time(&value))
            .transpose()?,
        message: row.try_get("message")?,
        consumed: row
            .try_get::<Option<i64>, _>("consumed")?
            .map(|value| value.max(0) as u64),
        limit: row
            .try_get::<Option<i64>, _>("limit_units")?
            .map(|value| value.max(0) as u64),
        observed_at: parse_time(&row.try_get::<String, _>("observed_at")?)?,
        source: parse_limit_source(&row.try_get::<String, _>("source")?)?,
    })
}

fn schedule_from_sql(row: &sqlx::sqlite::SqliteRow) -> Result<ResumeSchedule, StoreError> {
    let failover: Option<ResumeFailover> = row
        .try_get::<Option<String>, _>("failover_json")?
        .map(|json| serde_json::from_str(&json))
        .transpose()?;
    Ok(ResumeSchedule {
        schedule_id: row.try_get("schedule_id")?,
        thread_id: ThreadId::new(row.try_get::<String, _>("thread_id")?),
        scheduled_at: parse_time(&row.try_get::<String, _>("scheduled_at")?)?,
        resume_at: parse_time(&row.try_get::<String, _>("resume_at")?)?,
        attempt: row.try_get::<i64, _>("attempt")?.max(0) as u32,
        state: parse_state(&row.try_get::<String, _>("state")?)?,
        reason: row.try_get("reason")?,
        prompt: row.try_get("prompt")?,
        mode_ceiling: row
            .try_get::<Option<String>, _>("mode_ceiling")?
            .map(|json| serde_json::from_str(&json))
            .transpose()?,
        grant: row
            .try_get::<Option<String>, _>("grant_json")?
            .map(|json| serde_json::from_str(&json))
            .transpose()?,
        failover,
        last_error: row.try_get("last_error")?,
    })
}

/// Serializes a schedule's ceiling for storage.
fn ceiling_json(ceiling: Option<&RuntimeMode>) -> Result<Option<String>, StoreError> {
    ceiling
        .map(serde_json::to_string)
        .transpose()
        .map_err(Into::into)
}

fn parse_time(value: &str) -> Result<DateTime<Utc>, StoreError> {
    DateTime::parse_from_rfc3339(value)
        .map(|parsed| parsed.with_timezone(&Utc))
        .map_err(|error| StoreError::Data(error.to_string()))
}

fn provenance_str(value: UsageProvenance) -> &'static str {
    match value {
        UsageProvenance::SelfMetered => "self_metered",
        UsageProvenance::ProxyReported => "proxy_reported",
    }
}

fn parse_provenance(value: &str) -> Result<UsageProvenance, StoreError> {
    match value {
        "self_metered" | "self" => Ok(UsageProvenance::SelfMetered),
        "proxy_reported" | "proxy" => Ok(UsageProvenance::ProxyReported),
        other => Err(StoreError::Data(format!("unknown usage source `{other}`"))),
    }
}

fn cost_source_str(value: CostSource) -> &'static str {
    match value {
        CostSource::HarnessReported => "harness_reported",
        CostSource::PriceTable => "price_table",
        CostSource::ProxyReported => "proxy_reported",
        CostSource::Unknown => "unknown",
    }
}

fn parse_cost_source(value: &str) -> Result<CostSource, StoreError> {
    match value {
        "harness_reported" => Ok(CostSource::HarnessReported),
        "price_table" => Ok(CostSource::PriceTable),
        "proxy_reported" => Ok(CostSource::ProxyReported),
        "unknown" => Ok(CostSource::Unknown),
        other => Err(StoreError::Data(format!("unknown cost source `{other}`"))),
    }
}

fn limit_source_str(value: LimitSource) -> &'static str {
    match value {
        LimitSource::Harness => "harness",
        LimitSource::Proxy => "proxy",
        LimitSource::Provider => "provider",
    }
}

fn parse_limit_source(value: &str) -> Result<LimitSource, StoreError> {
    match value {
        "harness" => Ok(LimitSource::Harness),
        "proxy" => Ok(LimitSource::Proxy),
        "provider" => Ok(LimitSource::Provider),
        other => Err(StoreError::Data(format!("unknown limit source `{other}`"))),
    }
}

fn state_str(value: ResumeState) -> &'static str {
    match value {
        ResumeState::Scheduled => "scheduled",
        ResumeState::Waiting => "waiting",
        ResumeState::Fired => "fired",
        ResumeState::Cancelled => "cancelled",
        ResumeState::Exhausted => "exhausted",
    }
}

fn parse_state(value: &str) -> Result<ResumeState, StoreError> {
    match value {
        "scheduled" => Ok(ResumeState::Scheduled),
        "waiting" => Ok(ResumeState::Waiting),
        "fired" => Ok(ResumeState::Fired),
        "cancelled" => Ok(ResumeState::Cancelled),
        "exhausted" => Ok(ResumeState::Exhausted),
        other => Err(StoreError::Data(format!("unknown resume state `{other}`"))),
    }
}

fn harness_from_slug(slug: &str) -> Option<HarnessKind> {
    match slug {
        "claude-code" => Some(HarnessKind::ClaudeCode),
        "codex" => Some(HarnessKind::Codex),
        "opencode" => Some(HarnessKind::Opencode),
        "antigravity" => Some(HarnessKind::Antigravity),
        "acp" => Some(HarnessKind::Acp),
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    /// WP66: SQLite re-prepares a statement whose table changed after the
    /// connection read the schema (an upgrade adding a column on another
    /// connection), and a `*` that grew then has more columns than sqlx
    /// counted, which panicked its worker thread ("index out of bounds") and
    /// failed the read. Every read names its columns.
    #[tokio::test]
    async fn a_column_added_on_another_connection_leaves_reads_working() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meter.db");
        let store = MeterStore::connect(&path).await.unwrap();
        let now = Utc::now();
        store
            .insert_row(&row("row_1", UsageProvenance::SelfMetered))
            .await
            .unwrap();
        store
            .insert_limit(&LimitRecord {
                record_id: "limit_1".into(),
                thread_id: None,
                harness: None,
                account: None,
                provider: Some("anthropic".into()),
                model: None,
                reset_at: None,
                message: None,
                consumed: None,
                limit: None,
                observed_at: now,
                source: rein_protocol::LimitSource::Provider,
            })
            .await
            .unwrap();
        let schedule = |id: &str, thread: &str| ResumeSchedule {
            schedule_id: id.into(),
            thread_id: ThreadId::new(thread),
            scheduled_at: now,
            resume_at: now - chrono::Duration::seconds(5),
            attempt: 0,
            state: ResumeState::Scheduled,
            reason: "reset".into(),
            prompt: "continue".into(),
            mode_ceiling: None,
            grant: None,
            failover: None,
            last_error: None,
        };
        store
            .upsert_schedule(&schedule("s1", "th_1"))
            .await
            .unwrap();
        store
            .upsert_schedule(&schedule("s2", "th_2"))
            .await
            .unwrap();
        store
            .set_price_overrides(&std::collections::BTreeMap::from([(
                "claude-sonnet".to_owned(),
                Some(rein_protocol::ModelPriceOverride {
                    input_per_million: 1,
                    output_per_million: 2,
                    cache_read_per_million: None,
                    cache_write_per_million: None,
                }),
            )]))
            .await
            .unwrap();

        // Every pooled connection reads the schema; then another connection
        // adds a column to each table.
        make_every_connection_stale(
            &store,
            &path,
            &[
                "meter_usage",
                "meter_limits",
                "meter_schedules",
                "meter_price_overrides",
            ],
            "later",
        )
        .await;

        assert_eq!(store.all_rows().await.unwrap().len(), 1);
        assert_eq!(store.unsynced(10).await.unwrap().len(), 1);
        assert_eq!(store.limits(10).await.unwrap().len(), 1);
        assert_eq!(store.schedules().await.unwrap().len(), 2);
        assert!(store.schedule("s1").await.unwrap().is_some());
        assert_eq!(store.due_schedules(now).await.unwrap().len(), 2);
        assert_eq!(store.price_overrides().await.unwrap().len(), 1);
    }

    /// Makes every pooled connection read the schema, then adds `column` to
    /// each table from another connection, so each pooled connection holds a
    /// stale schema when it next prepares a statement.
    async fn make_every_connection_stale(
        store: &MeterStore,
        path: &std::path::Path,
        tables: &[&str],
        column: &str,
    ) {
        let max = store.pool.options().get_max_connections() as usize;
        let mut held = Vec::new();
        for _ in 0..max {
            let mut conn = store.pool.acquire().await.unwrap();
            sqlx::query(&format!("SELECT 1 FROM {} LIMIT 1", tables.join(", ")))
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
        for table in tables {
            sqlx::query(&format!("ALTER TABLE {table} ADD COLUMN {column} TEXT"))
                .execute(&other)
                .await
                .unwrap();
        }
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

    /// The schedule updates return the row they wrote. Each runs first after
    /// its own column change, so no earlier read has refreshed the schema of
    /// the connection it lands on.
    #[tokio::test]
    async fn schedule_updates_return_their_row_after_a_column_is_added_elsewhere() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("meter.db");
        let store = MeterStore::connect(&path).await.unwrap();
        let now = Utc::now();
        let schedule = |id: &str, thread: &str| ResumeSchedule {
            schedule_id: id.into(),
            thread_id: ThreadId::new(thread),
            scheduled_at: now,
            resume_at: now - chrono::Duration::seconds(5),
            attempt: 0,
            state: ResumeState::Scheduled,
            reason: "reset".into(),
            prompt: "continue".into(),
            mode_ceiling: None,
            grant: None,
            failover: None,
            last_error: None,
        };
        store
            .upsert_schedule(&schedule("s1", "th_1"))
            .await
            .unwrap();
        store
            .upsert_schedule(&schedule("s2", "th_2"))
            .await
            .unwrap();

        make_every_connection_stale(&store, &path, &["meter_schedules"], "later_a").await;
        let finished = store
            .finish_schedule(&schedule("s1", "th_1"), ResumeState::Fired, None)
            .await
            .unwrap()
            .expect("finish_schedule returns the row it wrote");
        assert_eq!(finished.state, ResumeState::Fired);

        make_every_connection_stale(&store, &path, &["meter_schedules"], "later_b").await;
        let cancelled = store
            .cancel_schedule(&ThreadId::new("th_2"))
            .await
            .unwrap()
            .expect("cancel_schedule returns the row it wrote");
        assert_eq!(cancelled.state, ResumeState::Cancelled);
    }

    #[tokio::test]
    async fn the_file_store_bounds_its_log_and_syncs_checkpoints_fully() {
        let dir = tempfile::tempdir().unwrap();
        let store = MeterStore::connect(dir.path().join("meter.db"))
            .await
            .unwrap();
        for (name, value) in rein_core::WAL_STORE_PRAGMAS {
            let found = rein_core::read_pragma(&store.pool, name).await.unwrap();
            assert_eq!(
                found, value,
                "{name}: WAL, NORMAL, full checkpoint syncs, a capped log"
            );
        }
    }

    #[tokio::test]
    async fn a_turn_recorded_during_a_merge_save_does_not_lock_it_out() {
        let dir = tempfile::tempdir().expect("tempdir");
        let store = MeterStore::connect(dir.path().join("meter.db"))
            .await
            .expect("store");
        let (read_tx, read_rx) = tokio::sync::oneshot::channel();
        let (go_tx, go_rx) = tokio::sync::oneshot::channel();
        store.pause_next_merge_save_for_tests(read_tx, go_rx);
        let saving = {
            let store = store.clone();
            tokio::spawn(async move {
                let merges = std::collections::BTreeMap::from([
                    ("a".to_owned(), "X".to_owned()),
                    ("b".to_owned(), "X".to_owned()),
                ]);
                store.replace_model_merges(&merges).await
            })
        };
        read_rx.await.expect("the save read the merges");
        // A turn finishes on another connection between the read and the
        // writes (WAL, a pool of five).
        let recording = {
            let store = store.clone();
            tokio::spawn(async move {
                store
                    .insert_row(&row("turn-1", UsageProvenance::SelfMetered))
                    .await
            })
        };
        tokio::time::sleep(std::time::Duration::from_millis(100)).await;
        go_tx.send(()).expect("resume the save");
        saving
            .await
            .expect("join")
            .expect("the merge save is not locked out by the turn");
        assert!(
            recording
                .await
                .expect("join")
                .expect("the turn is recorded")
        );
        assert_eq!(store.model_merges().await.expect("merges").len(), 2);
        assert_eq!(store.all_rows().await.expect("rows").len(), 1);
    }

    fn row(row_id: &str, source: UsageProvenance) -> UsageRow {
        let now = Utc::now();
        UsageRow {
            row_id: row_id.into(),
            thread_id: Some("th_1".into()),
            parent_thread_id: None,
            run_id: Some("run_1".into()),
            workspace: Some("/repo".into()),
            machine: Some("host".into()),
            account: None,
            harness: Some("claude-code".into()),
            model: Some("claude-sonnet".into()),
            provider: Some("anthropic".into()),
            credential: None,
            source,
            correlation_id: None,
            tokens_in: 10,
            tokens_out: 2,
            tokens_cached_read: 1,
            tokens_cached_creation: 0,
            cost_micros: 5,
            cost_source: CostSource::PriceTable,
            price_table: Some("test".into()),
            ttft_ms: Some(10),
            tps: Some(1.0),
            generation_ms: 2_000,
            wall_ms: 3_000,
            started_at: now,
            completed_at: now,
            ts: now,
            raw: None,
            deduped: false,
            synced: false,
        }
    }

    #[tokio::test]
    async fn reports_read_no_raw_payload() {
        let store = MeterStore::in_memory().await.unwrap();
        let mut stored = row("row_1", UsageProvenance::SelfMetered);
        stored.raw = Some(serde_json::json!({ "answer": "x".repeat(4096) }));
        store.insert_row(&stored).await.unwrap();

        let report = store.rows(&UsageFilter::default()).await.unwrap();
        assert_eq!(report.len(), 1);
        assert!(report[0].raw.is_none(), "a report row carries no payload");
        assert_eq!(report[0].tokens_in, 10);
        // Sync and the full read still carry it.
        assert!(store.unsynced(10).await.unwrap()[0].raw.is_some());
        assert!(store.all_rows().await.unwrap()[0].raw.is_some());
    }

    /// The plan SQLite picks for the statement [`MeterStore::rows`] runs.
    async fn rows_plan(store: &MeterStore, filter: &UsageFilter) -> Vec<String> {
        let (sql, binds) = rows_sql(filter);
        let explain = format!("EXPLAIN QUERY PLAN {sql}");
        let mut query = sqlx::query(&explain);
        for value in binds {
            query = query.bind(value);
        }
        query
            .fetch_all(&store.pool)
            .await
            .unwrap()
            .iter()
            .map(|row| row.try_get::<String, _>("detail").unwrap())
            .collect()
    }

    #[tokio::test]
    async fn dated_and_scoped_reports_seek_their_index() {
        let store = MeterStore::in_memory().await.unwrap();
        let base = "2026-01-01T00:00:00Z".parse::<DateTime<Utc>>().unwrap();
        for index in 0..200 {
            let mut stored = row(&format!("row_{index}"), UsageProvenance::SelfMetered);
            stored.thread_id = Some(format!("th_{}", index % 10));
            stored.workspace = Some(format!("/work/{}", index % 7));
            stored.started_at = base + chrono::Duration::minutes(index);
            stored.completed_at = stored.started_at;
            store.insert_row(&stored).await.unwrap();
        }
        let since = base + chrono::Duration::minutes(50);
        let until = base + chrono::Duration::minutes(60);

        let searches = |plan: &[String], index: &str| {
            plan.iter()
                .any(|step| step.starts_with("SEARCH") && step.contains(index))
        };
        let dated = UsageFilter {
            since: Some(since),
            until: Some(until),
            ..UsageFilter::default()
        };
        let plan = rows_plan(&store, &dated).await;
        assert!(searches(&plan, "meter_usage_started_idx"), "{plan:?}");
        assert_eq!(store.rows(&dated).await.unwrap().len(), 10);

        let since_only = UsageFilter {
            since: Some(since),
            ..UsageFilter::default()
        };
        let plan = rows_plan(&store, &since_only).await;
        assert!(searches(&plan, "meter_usage_started_idx"), "{plan:?}");

        let thread = UsageFilter {
            thread_id: Some("th_3".into()),
            since: Some(base),
            ..UsageFilter::default()
        };
        let plan = rows_plan(&store, &thread).await;
        assert!(searches(&plan, "meter_usage_thread_idx"), "{plan:?}");
        assert_eq!(store.rows(&thread).await.unwrap().len(), 20);

        let family = UsageFilter {
            thread_id: Some("th_3".into()),
            include_children: true,
            ..UsageFilter::default()
        };
        let plan = rows_plan(&store, &family).await;
        assert!(searches(&plan, "meter_usage_thread_idx"), "{plan:?}");
        assert!(searches(&plan, "meter_usage_parent_idx"), "{plan:?}");

        let workspace = UsageFilter {
            workspace: Some("/work/2".into()),
            ..UsageFilter::default()
        };
        let plan = rows_plan(&store, &workspace).await;
        assert!(searches(&plan, "meter_usage_workspace_idx"), "{plan:?}");
        assert_eq!(
            store.rows(&workspace).await.unwrap().len(),
            (0..200).filter(|index| index % 7 == 2).count()
        );

        // No filter at all still reads everything, oldest first.
        let everything = store.rows(&UsageFilter::default()).await.unwrap();
        assert_eq!(everything.len(), 200);
        assert!(
            everything
                .windows(2)
                .all(|pair| pair[0].started_at <= pair[1].started_at)
        );
    }

    #[tokio::test]
    async fn duplicated_row_ids_are_ignored() {
        let store = MeterStore::in_memory().await.unwrap();
        assert!(
            store
                .insert_row(&row("row_1", UsageProvenance::SelfMetered))
                .await
                .unwrap()
        );
        assert!(
            !store
                .insert_row(&row("row_1", UsageProvenance::SelfMetered))
                .await
                .unwrap()
        );
        assert_eq!(store.all_rows().await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn a_child_rows_parent_is_persisted_and_filterable() {
        let store = MeterStore::in_memory().await.unwrap();
        let mut child = row("child_1", UsageProvenance::SelfMetered);
        child.thread_id = Some("th_child".into());
        child.parent_thread_id = Some("th_parent".into());
        store.insert_row(&child).await.unwrap();

        let stored = store.all_rows().await.unwrap();
        assert_eq!(stored[0].parent_thread_id.as_deref(), Some("th_parent"));

        let only_parent = store
            .rows(&UsageFilter {
                thread_id: Some("th_parent".into()),
                ..UsageFilter::default()
            })
            .await
            .unwrap();
        assert!(only_parent.is_empty());
        let rolled_up = store
            .rows(&UsageFilter {
                thread_id: Some("th_parent".into()),
                include_children: true,
                ..UsageFilter::default()
            })
            .await
            .unwrap();
        assert_eq!(rolled_up.len(), 1);
        assert_eq!(rolled_up[0].row_id, "child_1");
    }

    #[tokio::test]
    async fn a_proxy_row_covered_by_a_self_row_is_deduped() {
        let store = MeterStore::in_memory().await.unwrap();
        store
            .insert_row(&row("self_1", UsageProvenance::SelfMetered))
            .await
            .unwrap();
        let proxy = row("proxy_1", UsageProvenance::ProxyReported);
        store.insert_row(&proxy).await.unwrap();
        let stored = store.all_rows().await.unwrap();
        let proxy = stored
            .iter()
            .find(|row| row.row_id == "proxy_1")
            .expect("proxy row stored");
        assert!(proxy.deduped, "proxy enrichment must not double count");
    }

    #[tokio::test]
    async fn correlation_ids_dedupe_even_when_the_provider_label_differs() {
        let store = MeterStore::in_memory().await.unwrap();
        let mut observed = row("self_1", UsageProvenance::SelfMetered);
        observed.correlation_id = Some("req_1".into());
        store.insert_row(&observed).await.unwrap();

        let mut reported = row("proxy_1", UsageProvenance::ProxyReported);
        reported.correlation_id = Some("req_1".into());
        reported.provider = Some("unknown-vendor".into());
        reported.model = Some("unknown-model".into());
        store.insert_row(&reported).await.unwrap();

        let stored = store.all_rows().await.unwrap();
        assert!(
            stored
                .iter()
                .find(|row| row.row_id == "proxy_1")
                .expect("proxy row stored")
                .deduped
        );
    }

    #[tokio::test]
    async fn an_unmatched_proxy_row_is_not_deduped() {
        let store = MeterStore::in_memory().await.unwrap();
        store
            .insert_row(&row("self_1", UsageProvenance::SelfMetered))
            .await
            .unwrap();
        let mut other = row("proxy_1", UsageProvenance::ProxyReported);
        other.thread_id = Some("th_2".into());
        other.run_id = Some("run_2".into());
        other.correlation_id = Some("req_2".into());
        other.provider = Some("openai".into());
        other.model = Some("gpt-6.1-sol".into());
        store.insert_row(&other).await.unwrap();
        let stored = store.all_rows().await.unwrap();
        assert!(
            !stored
                .iter()
                .find(|row| row.row_id == "proxy_1")
                .expect("proxy row stored")
                .deduped,
            "a distinct proxy call is real usage and must count"
        );
    }

    #[tokio::test]
    async fn schedules_round_trip_and_are_due_only_after_resume_at() {
        let store = MeterStore::in_memory().await.unwrap();
        let now = Utc::now();
        let schedule = ResumeSchedule {
            schedule_id: "sched_1".into(),
            thread_id: ThreadId::new("th_1"),
            scheduled_at: now,
            resume_at: now + chrono::Duration::seconds(5),
            attempt: 0,
            state: ResumeState::Scheduled,
            reason: "reset".into(),
            prompt: "continue".into(),
            mode_ceiling: Some(RuntimeMode::ApprovalRequired),
            grant: Some(rein_protocol::WorkGrant {
                client_id: "client-1".into(),
                family: "family-1".into(),
                ceiling: Some(RuntimeMode::ApprovalRequired),
            }),
            failover: None,
            last_error: None,
        };
        store.upsert_schedule(&schedule).await.unwrap();
        assert_eq!(store.schedules().await.unwrap(), vec![schedule.clone()]);
        assert!(store.due_schedules(now).await.unwrap().is_empty());
        assert_eq!(
            store
                .due_schedules(now + chrono::Duration::seconds(6))
                .await
                .unwrap(),
            vec![schedule]
        );
    }

    /// The per-second due check reads only live schedules: a history of
    /// fired and cancelled ones costs it nothing (ADR-124).
    #[tokio::test]
    async fn the_due_check_reads_only_live_schedules() {
        let store = MeterStore::in_memory().await.unwrap();
        let now = Utc::now();
        let schedule = |index: usize, state: ResumeState| ResumeSchedule {
            schedule_id: format!("sched_{index}"),
            thread_id: ThreadId::new(format!("th_{index}")),
            scheduled_at: now,
            resume_at: now - chrono::Duration::seconds(60),
            attempt: 0,
            state,
            reason: "reset".into(),
            prompt: "continue".into(),
            mode_ceiling: None,
            grant: None,
            failover: None,
            last_error: None,
        };
        for index in 0..200 {
            let state = if index % 2 == 0 {
                ResumeState::Fired
            } else {
                ResumeState::Cancelled
            };
            store
                .upsert_schedule(&schedule(index, state))
                .await
                .unwrap();
        }
        let live = schedule(1000, ResumeState::Waiting);
        store.upsert_schedule(&live).await.unwrap();
        store
            .upsert_schedule(&schedule(1001, ResumeState::Scheduled))
            .await
            .unwrap();

        let due = store.due_schedules(now).await.unwrap();
        assert_eq!(due.len(), 2);
        assert_eq!(
            store
                .due_rows_read
                .load(std::sync::atomic::Ordering::Relaxed),
            2,
            "only the two live rows are decoded"
        );
        let mut future = schedule(1002, ResumeState::Scheduled);
        future.resume_at = now + chrono::Duration::hours(1);
        store.upsert_schedule(&future).await.unwrap();
        let restored = store.live_schedules().await.unwrap();
        assert_eq!(restored.len(), 3);
        assert_eq!(restored.last().unwrap().schedule_id, future.schedule_id);
        assert_eq!(store.due_schedules(now).await.unwrap().len(), 2);
    }
}
