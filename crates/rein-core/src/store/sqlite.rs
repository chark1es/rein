//! SQLite implementation of the event store (ADR-003, ADR-012).
//!
//! SQLite is the daemon's durable cache and offline buffer, not the system of
//! record for relay-owned data. Writes are serialised through a single pool
//! connection because SQLite has one writer anyway, and that removes the
//! read-max-then-insert race on sequence assignment.
//!
//! A file-backed store runs in write-ahead-log mode with `synchronous=NORMAL`
//! (ADR-124): a commit appends to the log and does not wait for the disk, and
//! the log is synced at each checkpoint. A power cut can lose the last commits
//! (never corrupt the file); a crash of the daemon alone loses nothing. On
//! macOS that promise needs `checkpoint_fullfsync`, since a plain `fsync` there
//! leaves the data in the drive's cache; every rein store sets it through
//! [`wal_store_options`], with a cap on the log's size between checkpoints.
//! Reads
//! that only look (replays, pages, searches) can use a small pool of their own,
//! so they never queue behind a write.

use std::path::Path;
use std::time::Duration;

use async_trait::async_trait;
use chrono::{DateTime, Utc};
use rein_protocol::ThreadId;
use sha2::{Digest, Sha384};
use sqlx::migrate::Migrator;
use sqlx::sqlite::{
    SqliteAutoVacuum, SqliteConnectOptions, SqliteJournalMode, SqlitePoolOptions, SqliteSynchronous,
};
use sqlx::{SqliteConnection, SqlitePool, Transaction};

use crate::lifecycle::ThreadEvent;
use crate::store::{EventStore, StoreError, StoredEvent};

static MIGRATOR: Migrator = sqlx::migrate!("./migrations");

/// Rewrites the stored checksum of any applied migration whose SQL differs
/// from the embedded copy only in line endings.
///
/// sqlx checksums the exact migration text, so a binary built from a CRLF
/// checkout (the Windows release runner, before `.gitattributes` pinned SQL to
/// LF) refuses a database an LF build created, and the reverse. The daemon
/// then exits at startup. Same SQL, same schema: only the stamp is updated.
async fn restamp_line_ending_checksums(pool: &SqlitePool) -> Result<(), sqlx::Error> {
    let tracked: Option<String> = sqlx::query_scalar(
        "SELECT name FROM sqlite_master WHERE type = 'table' AND name = '_sqlx_migrations'",
    )
    .fetch_optional(pool)
    .await?;
    if tracked.is_none() {
        return Ok(());
    }
    for migration in MIGRATOR.iter() {
        let lf = migration.sql.replace("\r\n", "\n");
        let crlf = lf.replace('\n', "\r\n");
        for variant in [lf, crlf] {
            let digest = Sha384::digest(variant.as_bytes());
            if digest.as_slice() == migration.checksum.as_ref() {
                continue;
            }
            sqlx::query(
                "UPDATE _sqlx_migrations SET checksum = ? WHERE version = ? AND checksum = ?",
            )
            .bind(migration.checksum.as_ref())
            .bind(migration.version)
            .bind(digest.as_slice())
            .execute(pool)
            .await?;
        }
    }
    Ok(())
}

/// How long a connection waits for another writer (or a checkpoint) before a
/// statement fails with "database is locked".
const BUSY_TIMEOUT: Duration = Duration::from_secs(5);

/// How long a write waits for the one writer connection before it fails.
///
/// sqlx's default is 30 seconds. The writer can be held far longer than any
/// commit by a one-time job, the daemon building an index over an older
/// daemon's very large journal (ADR-124); a streamed reply waits behind it
/// instead of failing its appends with a pool timeout.
pub const WRITER_ACQUIRE_TIMEOUT: Duration = Duration::from_secs(10 * 60);

/// How many read-only connections a file-backed store keeps for reads.
const READ_CONNECTIONS: u32 = 4;

/// The size a store's write-ahead log is cut back to after a checkpoint.
///
/// A checkpoint restarts the log from its beginning but never shrinks the
/// file, so without a limit one burst (an index build, a big import, a replay
/// that held a reader while a long reply streamed) leaves a log of hundreds of
/// megabytes for the rest of a run that lasts weeks. 128 MiB, as t3code
/// settled on (#13684, #31804): a smaller cap costs write throughput.
pub const JOURNAL_SIZE_LIMIT_BYTES: u64 = 128 * 1024 * 1024;

/// The settings every file-backed rein SQLite store shares.
///
/// - Write-ahead logging with `synchronous=NORMAL`: a commit appends to the log
///   and does not wait for the disk; the log is synced at each checkpoint. A
///   power cut can lose the last commits, never corrupt the file.
/// - `checkpoint_fullfsync`: on macOS a checkpoint syncs with `F_FULLFSYNC`, so
///   the database pages really are on the disk before the log is reset (t3code
///   #19304). Other platforms ignore it. Ordinary commits stay cheap, since
///   `fullfsync` stays off.
/// - `journal_size_limit`: the log shrinks back to [`JOURNAL_SIZE_LIMIT_BYTES`]
///   after a checkpoint.
///
/// Each of these is per connection, so every connection gets them, readers
/// included (the last connection to close checkpoints).
pub fn wal_store_options(options: SqliteConnectOptions) -> SqliteConnectOptions {
    options
        .journal_mode(SqliteJournalMode::Wal)
        .synchronous(SqliteSynchronous::Normal)
        .pragma("checkpoint_fullfsync", "ON")
        .pragma("journal_size_limit", JOURNAL_SIZE_LIMIT_BYTES.to_string())
}

/// What every store built with [`wal_store_options`] reports, as
/// `(pragma, value)` pairs [`read_pragma`] returns: the log mode, NORMAL (1),
/// full checkpoint syncs and the log size cap.
pub const WAL_STORE_PRAGMAS: [(&str, &str); 4] = [
    ("journal_mode", "wal"),
    ("synchronous", "1"),
    ("checkpoint_fullfsync", "1"),
    ("journal_size_limit", "134217728"),
];

/// Reads a connection setting as text (`PRAGMA <name>`), for diagnostics and
/// tests. `name` must be a pragma name, never outside input.
pub async fn read_pragma(pool: &SqlitePool, name: &str) -> Result<String, sqlx::Error> {
    use sqlx::Row;
    let row = sqlx::query(&format!("PRAGMA {name}"))
        .fetch_one(pool)
        .await?;
    row.try_get::<String, _>(0)
        .or_else(|_| row.try_get::<i64, _>(0).map(|value| value.to_string()))
}

/// Updates the planner's statistics where they are missing or stale, as SQLite
/// advises when a long-lived connection opens (t3code #18471).
///
/// rein never ran `ANALYZE`, so the planner had no statistics for its partial
/// indexes. SQLite (3.46+) limits the work of each table's analysis, so this is
/// quick even on a large database. Best effort: a store that could not update
/// its statistics still works, so a failure is ignored.
pub async fn optimize_sqlite_on_open(pool: &SqlitePool) {
    // 0x10000: look at every table, not only those this connection used;
    // 0x0002: plus the default work.
    let _ = sqlx::query("PRAGMA optimize=0x10002").execute(pool).await;
}

/// Refreshes the planner's statistics on a store that has been open for a
/// while (SQLite advises every few hours). Best effort, like
/// [`optimize_sqlite_on_open`].
pub async fn optimize_sqlite(pool: &SqlitePool) {
    let _ = sqlx::query("PRAGMA optimize").execute(pool).await;
}

/// How large a store's file is and how much of it holds nothing (ADR-263).
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct StoreSpace {
    /// The database file, in bytes.
    pub file_bytes: u64,
    /// Pages deleted rows left behind, in bytes. SQLite writes new rows there
    /// first, and only a vacuum gives them back to the disk.
    pub free_bytes: u64,
}

/// One of the integer settings or counters SQLite answers `PRAGMA <name>`
/// with. `name` must be a pragma name, never outside input.
async fn pragma_u64(conn: &mut SqliteConnection, name: &str) -> Result<u64, sqlx::Error> {
    let value: i64 = sqlx::query_scalar(&format!("PRAGMA {name}"))
        .fetch_one(conn)
        .await?;
    Ok(u64::try_from(value).unwrap_or(0))
}

/// `PRAGMA auto_vacuum`'s answer for a file that can give free pages back a
/// few at a time.
const INCREMENTAL_AUTO_VACUUM: u64 = 2;

/// Durable SQLite-backed event log.
#[derive(Debug, Clone)]
pub struct SqliteEventStore {
    pool: SqlitePool,
    /// Connections for reads only. A file-backed store has its own few, so a
    /// replay never waits for a commit; an in-memory store shares `pool`,
    /// because a second connection would open a different, empty database.
    reader: SqlitePool,
}

impl SqliteEventStore {
    /// Opens (or creates) a database file and applies migrations.
    ///
    /// The file is switched to write-ahead logging on open, so a database an
    /// older daemon wrote in rollback mode converts the first time it opens.
    ///
    /// A new file can give free pages back a few at a time
    /// ([`Self::release_free_pages`]). A file from before ADR-263 cannot:
    /// SQLite ignores the setting there until [`Self::reclaim`] rebuilds it.
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self, StoreError> {
        let options = file_options(path.as_ref());
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .acquire_timeout(WRITER_ACQUIRE_TIMEOUT)
            .connect_with(options.clone().auto_vacuum(SqliteAutoVacuum::Incremental))
            .await?;
        Self::migrate(&pool).await?;
        optimize_sqlite_on_open(&pool).await;
        // Created after the migrations, so a reader never sees a half-built
        // schema. `query_only` makes a write sent here by mistake fail loudly
        // instead of racing the writer.
        let reader = SqlitePoolOptions::new()
            .max_connections(READ_CONNECTIONS)
            .connect_with(options.pragma("query_only", "ON"))
            .await?;
        Ok(Self { pool, reader })
    }

    /// Opens an in-memory database and applies migrations.
    ///
    /// The pool is deliberately capped at one connection so the database is not
    /// destroyed when the pool recycles a connection.
    pub async fn in_memory() -> Result<Self, StoreError> {
        let options = SqliteConnectOptions::new().in_memory(true);
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(options)
            .await?;
        Self::migrate(&pool).await?;
        Ok(Self {
            reader: pool.clone(),
            pool,
        })
    }

    async fn migrate(pool: &SqlitePool) -> Result<(), StoreError> {
        restamp_line_ending_checksums(pool).await?;
        MIGRATOR.run(pool).await?;
        Ok(())
    }

    /// Appends `events` inside a caller-owned transaction, so a caller can make
    /// the append atomic with writes of its own. The caller commits.
    pub async fn append_in(
        tx: &mut Transaction<'_, sqlx::Sqlite>,
        thread_id: &ThreadId,
        events: &[ThreadEvent],
    ) -> Result<Vec<StoredEvent>, StoreError> {
        let current: i64 = sqlx::query_scalar(
            "SELECT COALESCE(MAX(seq), 0) FROM thread_events WHERE thread_id = ?",
        )
        .bind(thread_id.as_str())
        .fetch_one(&mut **tx)
        .await?;

        let mut stored = Vec::with_capacity(events.len());
        let start = current.max(0) as u64 + 1;
        for (seq, event) in (start..).zip(events) {
            stored.push(insert_event(tx, thread_id, seq, event).await?);
        }
        Ok(stored)
    }

    /// Borrows the underlying pool for projections and diagnostics.
    ///
    /// This is the one writer connection: every write goes through it.
    pub fn pool(&self) -> &SqlitePool {
        &self.pool
    }

    /// Borrows the pool for reads that write nothing.
    ///
    /// A read here sees every commit the writer finished before it started,
    /// and never waits for one in progress.
    pub fn reader(&self) -> &SqlitePool {
        &self.reader
    }

    /// How much of the file holds nothing.
    pub async fn space(&self) -> Result<StoreSpace, StoreError> {
        let mut conn = self.reader.acquire().await?;
        let page = pragma_u64(&mut conn, "page_size").await?;
        let pages = pragma_u64(&mut conn, "page_count").await?;
        let free = pragma_u64(&mut conn, "freelist_count").await?;
        Ok(StoreSpace {
            file_bytes: page.saturating_mul(pages),
            free_bytes: page.saturating_mul(free),
        })
    }

    /// Rebuilds the file without its free pages (ADR-263), and lets it give
    /// later ones back a few at a time ([`Self::release_free_pages`]).
    ///
    /// SQLite's `VACUUM` is one transaction: a crash, a full disk or a power
    /// cut leaves the file as it was. Rows, sequences and `AUTOINCREMENT`
    /// counters are unchanged. It holds the one writer connection for its
    /// whole length and needs room for a second copy of the rows in the
    /// temporary folder and a third in the write-ahead log, so the caller
    /// checks both first; nothing calls this on its own.
    pub async fn reclaim(&self) -> Result<(), StoreError> {
        let mut conn = self.pool.acquire().await?;
        sqlx::query("PRAGMA auto_vacuum = INCREMENTAL")
            .execute(&mut *conn)
            .await?;
        sqlx::query("VACUUM").execute(&mut *conn).await?;
        // The smaller file is in the log until a checkpoint copies it over. A
        // reader still on the old one makes that wait for the next checkpoint.
        let _ = sqlx::query("PRAGMA wal_checkpoint(TRUNCATE)")
            .execute(&mut *conn)
            .await;
        Ok(())
    }

    /// Gives up to `max_pages` free pages back to the disk, leaving `keep` of
    /// them for the rows to come. Returns how many it gave back: none for a
    /// file that has to be rebuilt first ([`Self::reclaim`]).
    ///
    /// One write transaction, so a caller keeps `max_pages` small.
    pub async fn release_free_pages(&self, max_pages: u64, keep: u64) -> Result<u64, StoreError> {
        let mut conn = self.pool.acquire().await?;
        if pragma_u64(&mut conn, "auto_vacuum").await? != INCREMENTAL_AUTO_VACUUM {
            return Ok(0);
        }
        let before = pragma_u64(&mut conn, "freelist_count").await?;
        let pages = before.saturating_sub(keep).min(max_pages);
        // `incremental_vacuum(0)` would give back every page.
        if pages == 0 {
            return Ok(0);
        }
        sqlx::query(&format!("PRAGMA incremental_vacuum({pages})"))
            .execute(&mut *conn)
            .await?;
        let after = pragma_u64(&mut conn, "freelist_count").await?;
        Ok(before.saturating_sub(after))
    }
}

/// Connection settings for a database file: the shared store settings
/// ([`wal_store_options`]) and a bounded wait for the write lock.
fn file_options(path: &Path) -> SqliteConnectOptions {
    wal_store_options(
        SqliteConnectOptions::new()
            .filename(path)
            .create_if_missing(true)
            .foreign_keys(true)
            .busy_timeout(BUSY_TIMEOUT),
    )
}

#[async_trait]
impl EventStore for SqliteEventStore {
    async fn append(
        &self,
        thread_id: &ThreadId,
        events: &[ThreadEvent],
    ) -> Result<Vec<StoredEvent>, StoreError> {
        if events.is_empty() {
            return Ok(Vec::new());
        }

        let mut tx = self.pool.begin().await?;
        let stored = Self::append_in(&mut tx, thread_id, events).await?;
        tx.commit().await?;
        Ok(stored)
    }

    async fn read_since(
        &self,
        thread_id: &ThreadId,
        after: u64,
    ) -> Result<Vec<StoredEvent>, StoreError> {
        let rows: Vec<(i64, String, String)> = sqlx::query_as(
            "SELECT seq, event_json, recorded_at \
             FROM thread_events WHERE thread_id = ? AND seq > ? ORDER BY seq ASC",
        )
        .bind(thread_id.as_str())
        .bind(after as i64)
        .fetch_all(&self.reader)
        .await?;

        let mut events = Vec::with_capacity(rows.len());
        for (seq, event_json, recorded_at) in rows {
            let seq = seq as u64;
            let event = serde_json::from_str(&event_json)?;
            let recorded_at = DateTime::parse_from_rfc3339(&recorded_at)
                .map(|value| value.with_timezone(&Utc))
                .map_err(|_| StoreError::InvalidTimestamp {
                    seq,
                    value: recorded_at,
                })?;
            events.push(StoredEvent {
                seq,
                thread_id: thread_id.clone(),
                recorded_at,
                event,
            });
        }
        Ok(events)
    }
}

async fn insert_event(
    tx: &mut Transaction<'_, sqlx::Sqlite>,
    thread_id: &ThreadId,
    seq: u64,
    event: &ThreadEvent,
) -> Result<StoredEvent, StoreError> {
    let recorded_at = Utc::now();
    let event_json = serde_json::to_string(event)?;
    sqlx::query(
        "INSERT INTO thread_events (thread_id, seq, event_json, recorded_at) VALUES (?, ?, ?, ?)",
    )
    .bind(thread_id.as_str())
    .bind(seq as i64)
    .bind(&event_json)
    .bind(recorded_at.to_rfc3339())
    .execute(&mut **tx)
    .await?;
    Ok(StoredEvent {
        seq,
        thread_id: thread_id.clone(),
        recorded_at,
        event: event.clone(),
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::lifecycle::{ThreadState, apply_all};
    use rein_protocol::TurnStatus;

    fn events() -> Vec<ThreadEvent> {
        vec![
            ThreadEvent::TurnQueued { at: Utc::now() },
            ThreadEvent::TurnStarted { at: Utc::now() },
            ThreadEvent::TurnCompleted {
                status: TurnStatus::Completed,
                at: Utc::now(),
            },
        ]
    }

    #[tokio::test]
    async fn sqlite_append_read_and_resume() {
        let store = SqliteEventStore::in_memory().await.unwrap();
        let thread = ThreadId::new("th_sqlite");
        let expected = events();

        let stored = store.append(&thread, &expected).await.unwrap();
        assert_eq!(stored.len(), 3);
        assert_eq!(stored[0].seq, 1);

        let tail = store.read_since(&thread, 2).await.unwrap();
        assert_eq!(tail.len(), 1);
        assert_eq!(tail[0].seq, 3);
        assert_eq!(tail[0].event, expected[2]);

        let all = store.read_since(&thread, 0).await.unwrap();
        assert_eq!(all.len(), 3);
    }

    #[tokio::test]
    async fn sqlite_persists_across_reconnect() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        let thread = ThreadId::new("th_persist");

        {
            let store = SqliteEventStore::connect(&path).await.unwrap();
            store.append(&thread, &events()).await.unwrap();
        }

        let reopened = SqliteEventStore::connect(&path).await.unwrap();
        let all = reopened.read_since(&thread, 0).await.unwrap();
        assert_eq!(all.len(), 3, "the log survives a daemon restart");
        assert_eq!(all[2].seq, 3);
    }

    async fn pragma(pool: &SqlitePool, name: &str) -> String {
        read_pragma(pool, name).await.unwrap()
    }

    #[tokio::test]
    async fn a_file_store_writes_ahead_and_does_not_wait_for_the_disk() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteEventStore::connect(dir.path().join("events.db"))
            .await
            .unwrap();
        assert_eq!(pragma(store.pool(), "journal_mode").await, "wal");
        // 1 is NORMAL: a commit is not an fsync.
        assert_eq!(pragma(store.pool(), "synchronous").await, "1");
        assert_eq!(pragma(store.pool(), "busy_timeout").await, "5000");
        assert_eq!(pragma(store.reader(), "journal_mode").await, "wal");
        assert_eq!(pragma(store.reader(), "query_only").await, "1");
        for pool in [store.pool(), store.reader()] {
            // On macOS a checkpoint really reaches the disk (t3code #19304),
            // and the log shrinks back after a burst (t3code #13684).
            for (name, value) in WAL_STORE_PRAGMAS {
                assert_eq!(pragma(pool, name).await, value, "{name}");
            }
        }
        assert_eq!(
            store.pool().options().get_acquire_timeout(),
            WRITER_ACQUIRE_TIMEOUT,
            "a long one-time job on the writer makes appends wait, not fail"
        );
    }

    /// Whether the planner has statistics for the database at `path`.
    async fn has_statistics(path: &Path) -> bool {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect_with(SqliteConnectOptions::new().filename(path))
            .await
            .unwrap();
        let found: Option<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'table' AND name = 'sqlite_stat1'",
        )
        .fetch_optional(&pool)
        .await
        .unwrap();
        pool.close().await;
        found.is_some()
    }

    #[tokio::test]
    async fn opening_a_store_gives_the_planner_statistics() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        {
            let store = SqliteEventStore::connect(&path).await.unwrap();
            for index in 0..40 {
                let thread = ThreadId::new(format!("th_stats_{index}"));
                store.append(&thread, &events()).await.unwrap();
            }
            store.pool().close().await;
            store.reader().close().await;
        }
        let store = SqliteEventStore::connect(&path).await.unwrap();
        store.pool().close().await;
        store.reader().close().await;
        assert!(
            has_statistics(&path).await,
            "a store opened with data analyses its tables (t3code #18471)"
        );
    }

    #[tokio::test]
    async fn a_rollback_journal_database_converts_on_open_and_keeps_its_events() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        let thread = ThreadId::new("th_convert");
        {
            // What an older daemon left: the default rollback journal.
            let options = SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true)
                .journal_mode(SqliteJournalMode::Delete);
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(options)
                .await
                .unwrap();
            SqliteEventStore::migrate(&pool).await.unwrap();
            let store = SqliteEventStore {
                reader: pool.clone(),
                pool,
            };
            assert_eq!(pragma(store.pool(), "journal_mode").await, "delete");
            store.append(&thread, &events()).await.unwrap();
            store.pool().close().await;
        }
        let store = SqliteEventStore::connect(&path).await.unwrap();
        assert_eq!(pragma(store.pool(), "journal_mode").await, "wal");
        assert_eq!(store.read_since(&thread, 0).await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn a_read_sees_a_commit_at_once_and_a_reader_cannot_write() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteEventStore::connect(dir.path().join("events.db"))
            .await
            .unwrap();
        let thread = ThreadId::new("th_reader");
        store.append(&thread, &events()).await.unwrap();
        assert_eq!(store.read_since(&thread, 0).await.unwrap().len(), 3);
        let write = sqlx::query("DELETE FROM thread_events")
            .execute(store.reader())
            .await;
        assert!(write.is_err(), "the read pool refuses writes");
    }

    /// Fills `thread` with `count` events and deletes them behind the log's
    /// back, the way compaction frees pages.
    async fn fill_and_free(store: &SqliteEventStore, thread: &str, count: usize) {
        let events: Vec<ThreadEvent> = (0..count)
            .map(|index| ThreadEvent::GuestRequestAdded {
                request_id: format!("request-{index}-{}", "x".repeat(400)),
                at: Utc::now(),
            })
            .collect();
        store.append(&ThreadId::new(thread), &events).await.unwrap();
        sqlx::query("DELETE FROM thread_events WHERE thread_id = ?")
            .bind(thread)
            .execute(store.pool())
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn a_new_store_gives_free_pages_back_a_few_at_a_time() {
        let dir = tempfile::tempdir().unwrap();
        let store = SqliteEventStore::connect(dir.path().join("events.db"))
            .await
            .unwrap();
        assert_eq!(pragma(store.pool(), "auto_vacuum").await, "2");
        fill_and_free(&store, "th_gone", 2_000).await;
        let full = store.space().await.unwrap();
        assert!(full.free_bytes > 400_000, "{full:?}");
        assert_eq!(store.release_free_pages(20, 10).await.unwrap(), 20);
        while store.release_free_pages(50, 10).await.unwrap() > 0 {}
        let page: u64 = pragma(store.pool(), "page_size").await.parse().unwrap();
        let left = store.space().await.unwrap();
        assert_eq!(left.free_bytes, 10 * page, "the slack stays");
        assert!(left.file_bytes < full.file_bytes / 2, "{left:?}");
        // Reopening keeps the mode and the events.
        store
            .append(&ThreadId::new("th_kept"), &events())
            .await
            .unwrap();
        store.pool().close().await;
        store.reader().close().await;
        let store = SqliteEventStore::connect(dir.path().join("events.db"))
            .await
            .unwrap();
        assert_eq!(pragma(store.pool(), "auto_vacuum").await, "2");
        let kept = store.read_since(&ThreadId::new("th_kept"), 0).await;
        assert_eq!(kept.unwrap().len(), 3);
    }

    /// A store from before ADR-263 gives nothing back until it is rebuilt,
    /// and the rebuild keeps every row, sequence and counter.
    #[tokio::test]
    async fn reclaiming_an_older_store_shrinks_it_and_keeps_its_rows() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        {
            let pool = SqlitePoolOptions::new()
                .max_connections(1)
                .connect_with(file_options(&path))
                .await
                .unwrap();
            SqliteEventStore::migrate(&pool).await.unwrap();
            pool.close().await;
        }
        let store = SqliteEventStore::connect(&path).await.unwrap();
        assert_eq!(pragma(store.pool(), "auto_vacuum").await, "0");
        let kept = ThreadId::new("th_kept");
        store.append(&kept, &events()).await.unwrap();
        fill_and_free(&store, "th_gone", 2_000).await;
        let before = store.read_since(&kept, 0).await.unwrap();
        let next_id = "SELECT seq FROM sqlite_sequence WHERE name = 'thread_events'";
        let counter: i64 = sqlx::query_scalar(next_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(store.release_free_pages(100, 0).await.unwrap(), 0);
        let full = store.space().await.unwrap();

        store.reclaim().await.unwrap();

        let left = store.space().await.unwrap();
        assert_eq!(left.free_bytes, 0);
        assert!(left.file_bytes < full.file_bytes / 2, "{left:?}");
        assert_eq!(
            std::fs::metadata(&path).unwrap().len(),
            left.file_bytes,
            "the file itself is smaller, not only the log's copy"
        );
        assert_eq!(store.read_since(&kept, 0).await.unwrap(), before);
        let after: i64 = sqlx::query_scalar(next_id)
            .fetch_one(store.pool())
            .await
            .unwrap();
        assert_eq!(after, counter, "a freed id is never given out again");
        assert_eq!(pragma(store.pool(), "auto_vacuum").await, "2");
        let next = store
            .append(&kept, &[ThreadEvent::TurnQueued { at: Utc::now() }])
            .await
            .unwrap();
        assert_eq!(next[0].seq, 4);
    }

    /// Stamps migration 1 with `checksum`, as another build would have.
    async fn stamp_first_migration(path: &Path, checksum: &[u8]) {
        let store = SqliteEventStore::connect(path).await.unwrap();
        sqlx::query("UPDATE _sqlx_migrations SET checksum = ? WHERE version = 1")
            .bind(checksum)
            .execute(&store.pool)
            .await
            .unwrap();
    }

    #[tokio::test]
    async fn sqlite_opens_a_database_stamped_by_a_crlf_build() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        let thread = ThreadId::new("th_crlf");
        let first = MIGRATOR.iter().next().unwrap();
        let other_endings = if first.sql.contains("\r\n") {
            first.sql.replace("\r\n", "\n")
        } else {
            first.sql.replace('\n', "\r\n")
        };
        stamp_first_migration(&path, &Sha384::digest(other_endings.as_bytes())).await;
        {
            let store = SqliteEventStore::connect(&path).await.unwrap();
            store.append(&thread, &events()).await.unwrap();
        }
        let reopened = SqliteEventStore::connect(&path)
            .await
            .expect("a line-ending-only checksum difference does not block startup");
        assert_eq!(reopened.read_since(&thread, 0).await.unwrap().len(), 3);
    }

    #[tokio::test]
    async fn sqlite_still_rejects_a_modified_migration() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        stamp_first_migration(&path, &Sha384::digest(b"-- some other schema\n")).await;
        let error = SqliteEventStore::connect(&path).await.unwrap_err();
        assert!(matches!(error, StoreError::Migration(_)), "{error}");
    }

    #[tokio::test]
    async fn sqlite_per_thread_sequences_and_isolation() {
        let store = SqliteEventStore::in_memory().await.unwrap();
        let one = ThreadId::new("th_one");
        let two = ThreadId::new("th_two");

        store.append(&one, &events()).await.unwrap();
        let other = store
            .append(&two, &[ThreadEvent::TurnQueued { at: Utc::now() }])
            .await
            .unwrap();
        assert_eq!(other[0].seq, 1);
        assert_eq!(store.read_since(&one, 0).await.unwrap().len(), 3);
        assert_eq!(store.read_since(&two, 0).await.unwrap().len(), 1);
    }

    #[tokio::test]
    async fn sqlite_replay_rebuilds_state() {
        let store = SqliteEventStore::in_memory().await.unwrap();
        let thread = ThreadId::new("th_replay");
        store.append(&thread, &events()).await.unwrap();

        let domain: Vec<ThreadEvent> = store
            .read_since(&thread, 0)
            .await
            .unwrap()
            .into_iter()
            .map(|stored| stored.event)
            .collect();
        let state = apply_all(ThreadState::new(Utc::now()), &domain);
        assert_eq!(state.turn_count, 1);
    }
}
