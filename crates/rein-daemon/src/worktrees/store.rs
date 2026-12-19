//! Durable worktree observations.
//!
//! Only what cannot be derived live is stored: worktrees an agent or its
//! harness created or touched, and which threads accessed them. Subagent
//! worktrees come from the supervisor and thread workspaces from the thread
//! list, so neither is persisted here.

use std::path::Path;

use chrono::{DateTime, Utc};
use rein_protocol::WorktreeOrigin;
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row as _, SqlitePool};

/// One thread's recorded access to a worktree.
#[derive(Clone, Debug)]
pub struct StoredAccess {
    /// Thread that used the worktree.
    pub thread_id: String,
    /// Subagent id, when the thread is a subagent child.
    pub subagent_id: Option<String>,
    /// When the access was last seen.
    pub last_seen: DateTime<Utc>,
}

/// One observed worktree with its accesses.
#[derive(Clone, Debug)]
pub struct StoredWorktree {
    /// Absolute worktree path.
    pub path: String,
    /// Main worktree of the repository.
    pub repo: String,
    /// Branch when last seen.
    pub branch: Option<String>,
    /// Who created it. A thread worktree rein made is `thread`, so it stays
    /// listed after its thread is deleted.
    pub origin: WorktreeOrigin,
    /// First observation.
    pub first_seen: DateTime<Utc>,
    /// Latest observation.
    pub last_seen: DateTime<Utc>,
    /// Threads that used it.
    pub accesses: Vec<StoredAccess>,
}

/// SQLite handle for observed worktrees.
#[derive(Clone, Debug)]
pub struct WorktreeStore {
    pool: SqlitePool,
}

fn origin_slug(origin: WorktreeOrigin) -> &'static str {
    match origin {
        WorktreeOrigin::Subagent => "subagent",
        WorktreeOrigin::Thread => "thread",
        WorktreeOrigin::Harness => "harness",
    }
}

fn origin_from_slug(slug: &str) -> WorktreeOrigin {
    match slug {
        "subagent" => WorktreeOrigin::Subagent,
        "thread" => WorktreeOrigin::Thread,
        _ => WorktreeOrigin::Harness,
    }
}

fn parse_time(text: &str) -> DateTime<Utc> {
    match DateTime::parse_from_rfc3339(text) {
        Ok(time) => time.with_timezone(&Utc),
        Err(error) => {
            tracing::warn!(%error, timestamp = text, "could not parse a stored worktree timestamp");
            Utc::now()
        }
    }
}

impl WorktreeStore {
    /// Opens (or creates) `worktrees.db`.
    pub async fn connect(path: impl AsRef<Path>) -> Result<Self, sqlx::Error> {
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
            .max_connections(3)
            .connect_with(options)
            .await?;
        let store = Self::from_pool(pool).await?;
        // Refresh the planner's statistics once per open (ADR-209).
        rein_core::optimize_sqlite_on_open(&store.pool).await;
        Ok(store)
    }

    /// An in-memory database for tests.
    pub async fn in_memory() -> Result<Self, sqlx::Error> {
        let pool = SqlitePoolOptions::new()
            .max_connections(1)
            .connect("sqlite::memory:")
            .await?;
        Self::from_pool(pool).await
    }

    async fn from_pool(pool: SqlitePool) -> Result<Self, sqlx::Error> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS worktrees (
                path       TEXT PRIMARY KEY,
                repo       TEXT NOT NULL,
                branch     TEXT,
                origin     TEXT NOT NULL,
                first_seen TEXT NOT NULL,
                last_seen  TEXT NOT NULL
            )",
        )
        .execute(&pool)
        .await?;
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS worktree_access (
                path        TEXT NOT NULL,
                thread_id   TEXT NOT NULL,
                subagent_id TEXT,
                last_seen   TEXT NOT NULL,
                PRIMARY KEY (path, thread_id)
            )",
        )
        .execute(&pool)
        .await?;
        Ok(Self { pool })
    }

    /// Records that `thread_id` used the worktree at `path`.
    // Every column is written together in one transaction; a struct would only
    // move the argument list to the call sites.
    #[allow(clippy::too_many_arguments)]
    pub async fn record(
        &self,
        path: &str,
        repo: &str,
        branch: Option<&str>,
        origin: WorktreeOrigin,
        thread_id: &str,
        subagent_id: Option<&str>,
        now: DateTime<Utc>,
    ) -> Result<(), sqlx::Error> {
        let now = now.to_rfc3339();
        let mut tx = self.pool.begin().await?;
        sqlx::query(
            "INSERT INTO worktrees (path, repo, branch, origin, first_seen, last_seen)
             VALUES (?, ?, ?, ?, ?, ?)
             ON CONFLICT(path) DO UPDATE SET
                repo = excluded.repo,
                branch = excluded.branch,
                -- A thread's own checkout must never be relabelled as a
                -- harness-made one; the stronger owner wins whichever arrived
                -- first.
                origin = CASE
                    WHEN worktrees.origin = 'harness' AND excluded.origin <> 'harness'
                    THEN excluded.origin
                    ELSE worktrees.origin
                END,
                last_seen = excluded.last_seen",
        )
        .bind(path)
        .bind(repo)
        .bind(branch)
        .bind(origin_slug(origin))
        .bind(&now)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        sqlx::query(
            "INSERT INTO worktree_access (path, thread_id, subagent_id, last_seen)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(path, thread_id) DO UPDATE SET
                subagent_id = excluded.subagent_id,
                last_seen = excluded.last_seen",
        )
        .bind(path)
        .bind(thread_id)
        .bind(subagent_id)
        .bind(&now)
        .execute(&mut *tx)
        .await?;
        tx.commit().await
    }

    /// Loads every observed worktree with its accesses.
    pub async fn load(&self) -> Result<Vec<StoredWorktree>, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT path, repo, branch, origin, first_seen, last_seen FROM worktrees
             ORDER BY last_seen DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut worktrees: Vec<StoredWorktree> = Vec::with_capacity(rows.len());
        for row in rows {
            worktrees.push(StoredWorktree {
                path: row.try_get("path")?,
                repo: row.try_get("repo")?,
                branch: row.try_get("branch")?,
                origin: origin_from_slug(&row.try_get::<String, _>("origin")?),
                first_seen: parse_time(&row.try_get::<String, _>("first_seen")?),
                last_seen: parse_time(&row.try_get::<String, _>("last_seen")?),
                accesses: Vec::new(),
            });
        }
        let rows = sqlx::query(
            "SELECT path, thread_id, subagent_id, last_seen FROM worktree_access
             ORDER BY last_seen DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        for row in rows {
            let path: String = row.try_get("path")?;
            if let Some(worktree) = worktrees.iter_mut().find(|entry| entry.path == path) {
                worktree.accesses.push(StoredAccess {
                    thread_id: row.try_get("thread_id")?,
                    subagent_id: row.try_get("subagent_id")?,
                    last_seen: parse_time(&row.try_get::<String, _>("last_seen")?),
                });
            }
        }
        Ok(worktrees)
    }

    /// Forgets one worktree and its accesses.
    pub async fn delete(&self, path: &str) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        sqlx::query("DELETE FROM worktree_access WHERE path = ?")
            .bind(path)
            .execute(&mut *tx)
            .await?;
        sqlx::query("DELETE FROM worktrees WHERE path = ?")
            .bind(path)
            .execute(&mut *tx)
            .await?;
        tx.commit().await
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn the_file_store_bounds_its_log_and_syncs_checkpoints_fully() {
        let dir = tempfile::tempdir().unwrap();
        let store = WorktreeStore::connect(dir.path().join("worktrees.db"))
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
    async fn observations_round_trip_and_delete() {
        let store = WorktreeStore::in_memory().await.expect("store");
        let now = Utc::now();
        store
            .record(
                "/r/wt",
                "/r",
                Some("feat"),
                WorktreeOrigin::Thread,
                "th_1",
                None,
                now,
            )
            .await
            .expect("record");
        store
            .record(
                "/r/wt",
                "/r",
                Some("feat"),
                WorktreeOrigin::Harness,
                "th_2",
                Some("sa_1"),
                now,
            )
            .await
            .expect("record again");
        let loaded = store.load().await.expect("load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].accesses.len(), 2);
        assert_eq!(loaded[0].branch.as_deref(), Some("feat"));
        // The first origin wins, so a thread's own worktree stays `thread`.
        assert_eq!(loaded[0].origin, WorktreeOrigin::Thread);
        store.delete("/r/wt").await.expect("delete");
        assert!(store.load().await.expect("load").is_empty());
    }

    /// A worktree first seen while an agent worked in it becomes the thread's
    /// own as soon as the thread's workspace names it; a later harness touch
    /// never takes that back.
    #[tokio::test]
    async fn a_thread_origin_beats_a_harness_origin_whichever_is_recorded_first() {
        let now = Utc::now();
        let store = WorktreeStore::in_memory().await.expect("store");

        store
            .record(
                "/r/wt",
                "/r",
                Some("feat"),
                WorktreeOrigin::Harness,
                "th_1",
                None,
                now,
            )
            .await
            .expect("harness first");
        store
            .record(
                "/r/wt",
                "/r",
                Some("feat"),
                WorktreeOrigin::Thread,
                "th_1",
                None,
                now,
            )
            .await
            .expect("thread second");
        let loaded = store.load().await.expect("load");
        assert_eq!(
            loaded[0].origin,
            WorktreeOrigin::Thread,
            "a thread's own checkout is not relabelled by an earlier harness sighting"
        );

        store
            .record(
                "/r/wt",
                "/r",
                Some("feat"),
                WorktreeOrigin::Harness,
                "th_1",
                None,
                now,
            )
            .await
            .expect("harness third");
        assert_eq!(
            store.load().await.expect("load")[0].origin,
            WorktreeOrigin::Thread,
            "a later harness sighting never takes the thread origin back"
        );

        store
            .record(
                "/r/sub",
                "/r",
                Some("rein/sa-1"),
                WorktreeOrigin::Harness,
                "th_1",
                Some("sa_1"),
                now,
            )
            .await
            .expect("harness");
        store
            .record(
                "/r/sub",
                "/r",
                Some("rein/sa-1"),
                WorktreeOrigin::Subagent,
                "th_1",
                Some("sa_1"),
                now,
            )
            .await
            .expect("subagent");
        let subagent = store
            .load()
            .await
            .expect("load")
            .into_iter()
            .find(|worktree| worktree.path == "/r/sub")
            .expect("subagent worktree");
        assert_eq!(subagent.origin, WorktreeOrigin::Subagent);
    }
}
