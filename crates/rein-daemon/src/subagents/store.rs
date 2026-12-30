//! Durable subagent records (ADR-038).
//!
//! The supervisor's live map is a cache. Every mutation is also written to
//! `subagents.db` so the parent's `Delegated` card, the child's status and its
//! result survive a daemon restart. The journal still owns the parent's
//! transcript; this table is what the panel reads after a restart, before any
//! child turn can happen again.

use std::path::{Path, PathBuf};

use chrono::{DateTime, Utc};
use rein_protocol::{SubagentView, ThreadId};
use serde::{Deserialize, Serialize};
use sqlx::sqlite::{SqliteConnectOptions, SqlitePoolOptions};
use sqlx::{Row as _, SqlitePool};

/// One persisted supervisor record.
#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredRecord {
    /// The wire view shown to clients.
    pub view: SubagentView,
    /// Turns the child started.
    pub turns_started: u32,
    /// Turns the child completed.
    pub turns_completed: u32,
    /// A cancel raced or interrupted the child.
    pub cancel_requested: bool,
    /// Why a budget was exceeded, when it was.
    pub budget_error: Option<String>,
    /// Last harness error observed on the child.
    pub last_error: Option<String>,
    /// Parent repository, when the child ran in a worktree.
    pub repo: Option<PathBuf>,
    /// Worktree path, when the child ran in one.
    pub worktree: Option<PathBuf>,
    /// Wall-clock time spent paused on a usage limit.
    pub paused_ms: u64,
    /// When the current pause started, as Unix milliseconds.
    pub paused_since_ms: Option<i64>,
    /// The computer that asked for this child, when it is another (ADR-157).
    #[serde(default)]
    pub origin: Option<super::RemoteOrigin>,
    /// A stop decided here that the child's computer has not confirmed yet.
    #[serde(default)]
    pub stop_owed: bool,
    /// The child thread's tokens before its current run (a follow-up).
    #[serde(default)]
    pub token_base: u64,
    /// When the current run began, as Unix milliseconds, when a follow-up
    /// began it after the record was created.
    #[serde(default)]
    pub run_since_ms: Option<i64>,
    /// The child thread's last journal sequence before its current run (a
    /// follow-up): the run's answer and usage are read after it.
    #[serde(default)]
    pub run_from_seq: Option<u64>,
    /// The run ended and its parent agent has not had the result yet: the
    /// parent is told once it is idle (ADR-225). Older rows read `false`, so
    /// an upgrade never wakes a parent for a result from before it.
    #[serde(default)]
    pub wake_owed: bool,
    /// The outside grant the turn that started the current run carried, when
    /// one did: the parent's wake runs under it, and not at all once it is
    /// revoked (ADR-225).
    #[serde(default)]
    pub wake_grant: Option<rein_protocol::WorkGrant>,
    /// `wake_grant` is the current run's own: written `true` from ADR-225 on.
    /// A record an older daemon saved reads `false`, and its run, if it was
    /// still going at the upgrade, ends without waking the parent: nothing
    /// says what authority that wake would have run under.
    #[serde(default)]
    pub grant_recorded: bool,
    /// What the request that started it asked for, hashed, when it named a
    /// request id: a resend must ask for the same.
    #[serde(default)]
    pub request_hash: Option<String>,
    /// The child's last turn completed and the run waits for work it started
    /// (ADR-250). An older daemon that reads the record ends it failed at its
    /// next start, as it does any running child it does not continue.
    #[serde(default)]
    pub waiting: bool,
    /// A turn of the child completed, in this run or an earlier one, so its
    /// checkout and branch are never discarded (ADR-250). Older rows read
    /// `false`; the restore fills it in for a run still going.
    #[serde(default)]
    pub answered: bool,
}

pub(super) struct ReservedRun {
    pub id: Option<String>,
    pub parent: Option<ThreadId>,
    pub child: Option<ThreadId>,
    // None means an older or unreadable identity. Some(None) is a run
    // known to have no local idempotency key.
    pub request: Option<Option<String>>,
    pub alternate_request: Option<String>,
}

impl StoredRecord {
    pub(super) fn pending_stop(&self) -> bool {
        // A peer stop can be owed even on a terminal card. A local cancel
        // flag alone is historical once the run has finished.
        self.stop_owed || (self.cancel_requested && !self.view.is_terminal())
    }

    /// Timestamp used for `updated_at`.
    pub fn updated_at(&self) -> DateTime<Utc> {
        Utc::now()
    }
}

/// SQLite handle for supervisor records.
#[derive(Clone, Debug)]
pub struct SubagentStore {
    pool: SqlitePool,
}

fn local_request(record: &StoredRecord) -> Option<&str> {
    record
        .view
        .launch
        .request_id
        .as_deref()
        .filter(|_| record.origin.is_none())
}

fn request_json(record: &StoredRecord) -> String {
    serde_json::to_string(&local_request(record)).expect("optional string")
}

impl SubagentStore {
    /// Opens (or creates) the record database.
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
            "CREATE TABLE IF NOT EXISTS daemon_subagents (
                subagent_id      TEXT PRIMARY KEY,
                parent_thread_id TEXT NOT NULL,
                child_thread_id  TEXT,
                state            TEXT NOT NULL,
                created_at       TEXT NOT NULL,
                updated_at       TEXT NOT NULL,
                record_json      TEXT NOT NULL
            )",
        )
        .execute(&pool)
        .await?;
        let has_key: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM pragma_table_info('daemon_subagents') WHERE name='request_json'",
        )
        .fetch_one(&pool)
        .await?;
        if has_key == 0 {
            sqlx::query("ALTER TABLE daemon_subagents ADD COLUMN request_json TEXT")
                .execute(&pool)
                .await?;
        }
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS daemon_subagents_parent_idx
             ON daemon_subagents (parent_thread_id, created_at)",
        )
        .execute(&pool)
        .await?;
        Ok(Self { pool })
    }

    /// Inserts or replaces one record.
    pub async fn upsert(&self, record: &StoredRecord) -> Result<(), sqlx::Error> {
        Self::write(&self.pool, record).await
    }

    pub(super) async fn upsert_batch(&self, records: &[StoredRecord]) -> Result<(), sqlx::Error> {
        let mut tx = self.pool.begin().await?;
        for record in records {
            Self::write(&mut *tx, record).await?;
        }
        tx.commit().await
    }

    async fn write<'a>(
        executor: impl sqlx::Executor<'a, Database = sqlx::Sqlite>,
        record: &StoredRecord,
    ) -> Result<(), sqlx::Error> {
        let json =
            serde_json::to_string(record).map_err(|error| sqlx::Error::Encode(Box::new(error)))?;
        sqlx::query(
            "INSERT INTO daemon_subagents
                (subagent_id, parent_thread_id, child_thread_id, state, created_at, updated_at,
                 record_json,request_json)
             VALUES (?, ?, ?, ?, ?, ?, ?, ?)
             ON CONFLICT(subagent_id) DO UPDATE SET
                parent_thread_id = excluded.parent_thread_id,
                child_thread_id = excluded.child_thread_id,
                state = excluded.state,
                updated_at = excluded.updated_at,
                record_json = excluded.record_json, request_json=excluded.request_json",
        )
        .bind(record.view.subagent_id.as_str())
        .bind(record.view.parent_thread_id.as_str())
        .bind(record.view.child_thread_id.as_ref().map(ThreadId::as_str))
        .bind(format!("{:?}", record.view.state))
        .bind(record.view.created_at.to_rfc3339())
        .bind(record.updated_at().to_rfc3339())
        .bind(json)
        .bind(request_json(record))
        .execute(executor)
        .await?;
        Ok(())
    }

    /// Loads every record, newest first.
    #[cfg(test)]
    pub async fn load(&self) -> Result<Vec<StoredRecord>, sqlx::Error> {
        self.restore(&mut Vec::new()).await
    }

    pub(super) async fn restore(
        &self,
        reserved: &mut Vec<ReservedRun>,
    ) -> Result<Vec<StoredRecord>, sqlx::Error> {
        let rows = sqlx::query(
            "SELECT subagent_id, parent_thread_id, child_thread_id, request_json, record_json FROM daemon_subagents ORDER BY created_at DESC",
        )
        .fetch_all(&self.pool)
        .await?;
        let mut records = Vec::with_capacity(rows.len());
        for row in rows {
            let id = row.try_get::<&str, _>("subagent_id").ok();
            let parent = row.try_get::<&str, _>("parent_thread_id").ok();
            // An actual SQL NULL is a known absent child. A decode error
            // must never agree with a record that has no child.
            let child = row.try_get::<Option<&str>, _>("child_thread_id").ok();
            let json = row.try_get::<&str, _>("record_json").ok();
            let record = json.and_then(|json| serde_json::from_str::<StoredRecord>(json).ok());
            // Only SQL NULL predates the independent key. JSON null is
            // affirmative evidence that there was no local request id.
            let stored = row.try_get::<Option<&str>, _>("request_json");
            let legacy = matches!(stored, Ok(None));
            let request = stored
                .ok()
                .flatten()
                .and_then(|encoded| serde_json::from_str::<Option<String>>(encoded).ok());
            match record {
                Some(record)
                    if (legacy
                        || request.as_ref().map(|r| r.as_deref())
                            == Some(local_request(&record)))
                        && Some(record.view.subagent_id.as_str()) == id
                        && Some(record.view.parent_thread_id.as_str()) == parent
                        && Some(record.view.child_thread_id.as_ref().map(ThreadId::as_str))
                            == child =>
                {
                    if legacy {
                        sqlx::query("UPDATE daemon_subagents SET request_json=? WHERE subagent_id=? AND request_json IS NULL AND record_json=?")
                            .bind(request_json(&record)).bind(id).bind(json).execute(&self.pool).await?;
                    }
                    records.push(record);
                }
                record => {
                    // A decoded payload can supply missing identities for a
                    // hold only. It never authorises a launch or a repair write.
                    let view = record.as_ref().map(|record| &record.view);
                    tracing::warn!(?id, "reserving an unreadable subagent record");
                    let held = ReservedRun {
                        alternate_request: record
                            .as_ref()
                            .and_then(local_request)
                            .map(str::to_owned),
                        request,
                        id: id
                            .or_else(|| view.map(|v| v.subagent_id.as_str()))
                            .map(str::to_owned),
                        parent: parent
                            .map(ThreadId::new)
                            .or_else(|| view.map(|v| v.parent_thread_id.clone())),
                        child: child
                            .map(|id| id.map(ThreadId::new))
                            .unwrap_or_else(|| view.and_then(|v| v.child_thread_id.clone())),
                    };
                    // Either copy could identify the real child and owner.
                    if let Some(view) = view
                        && (held.id.as_deref() != Some(view.subagent_id.as_str())
                            || held.parent.as_ref() != Some(&view.parent_thread_id)
                            || held.child != view.child_thread_id)
                    {
                        reserved.push(ReservedRun {
                            id: Some(view.subagent_id.as_str().to_owned()),
                            parent: Some(view.parent_thread_id.clone()),
                            child: view.child_thread_id.clone(),
                            request: held.request.clone(),
                            alternate_request: held.alternate_request.clone(),
                        });
                    }
                    reserved.push(held);
                }
            }
        }
        Ok(records)
    }

    /// Removes one record (tests and explicit cleanup).
    pub async fn remove(&self, subagent_id: &str) -> Result<(), sqlx::Error> {
        sqlx::query("DELETE FROM daemon_subagents WHERE subagent_id = ?")
            .bind(subagent_id)
            .execute(&self.pool)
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
        let store = SubagentStore::connect(dir.path().join("subagents.db"))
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
    async fn records_round_trip_through_sqlite() {
        let store = SubagentStore::in_memory().await.expect("store");
        let view = SubagentView {
            subagent_id: rein_protocol::SubagentId::new("sa_1"),
            parent_thread_id: ThreadId::new("th_parent"),
            child_thread_id: Some(ThreadId::new("th_child")),
            task: "do the thing".into(),
            harness: rein_protocol::HarnessKind::Codex,
            host: rein_protocol::HostId::new("host_local"),
            model: "gpt-5".into(),
            isolation: rein_protocol::SubagentIsolation::Shared,
            workspace_path: "/tmp/repo".into(),
            branch: None,
            depth: 1,
            state: rein_protocol::SubagentState::Scheduled,
            agent_state: rein_protocol::AgentState::Scheduled,
            progress: Default::default(),
            budget: Default::default(),
            context: Default::default(),
            credential: rein_protocol::SubagentCredential {
                label: "parent".into(),
                shared_with_parent: true,
            },
            created_at: Utc::now(),
            started_at: None,
            finished_at: None,
            result: None,
            remote: None,
            nested: None,
            launch: rein_protocol::SubagentLaunch {
                request_id: Some("repeat".into()),
                ..Default::default()
            },
        };
        store
            .upsert(&StoredRecord {
                view: view.clone(),
                turns_started: 1,
                turns_completed: 0,
                cancel_requested: false,
                budget_error: None,
                last_error: None,
                repo: None,
                worktree: None,
                paused_ms: 0,
                paused_since_ms: None,
                origin: None,
                stop_owed: false,
                token_base: 0,
                run_since_ms: None,
                run_from_seq: None,
                wake_owed: false,
                wake_grant: None,
                grant_recorded: true,
                request_hash: None,
                waiting: true,
                answered: true,
            })
            .await
            .expect("upsert");
        let loaded = store.load().await.expect("load");
        assert_eq!(loaded.len(), 1);
        assert_eq!(loaded[0].view, view);
        assert_eq!(
            loaded[0].view.state,
            rein_protocol::SubagentState::Scheduled
        );
        assert!(loaded[0].grant_recorded);
        assert!(loaded[0].waiting);
        assert!(loaded[0].answered);

        // A record an older daemon wrote has no `grant_recorded`: it reads
        // `false`, so its run's wake is never sent (ADR-225).
        let mut legacy = serde_json::to_value(&loaded[0]).expect("json");
        let fields = legacy.as_object_mut().expect("object");
        fields.remove("grant_recorded");
        fields.remove("wake_grant");
        fields.remove("wake_owed");
        fields.remove("request_hash");
        fields.remove("waiting");
        fields.remove("answered");
        let legacy: StoredRecord = serde_json::from_value(legacy).expect("legacy record");
        assert!(!legacy.grant_recorded);
        assert!(!legacy.waiting);
        assert!(!legacy.answered);
        // Invalid UTF-8 in any independent identity quarantines this
        // record. Keep a healthy neighbour live and the damaged bytes intact.
        let mut healthy = loaded[0].clone();
        healthy.view.subagent_id = rein_protocol::SubagentId::new("sa_2");
        healthy.view.parent_thread_id = ThreadId::new("other");
        healthy.view.child_thread_id = None;
        store.upsert(&healthy).await.unwrap();
        for column in ["child_thread_id", "parent_thread_id", "subagent_id"] {
            sqlx::query(&format!(
                "UPDATE daemon_subagents SET {column}=CAST(x'ff' AS TEXT) WHERE subagent_id='sa_1'"
            ))
            .execute(&store.pool)
            .await
            .unwrap();
            let mut held = Vec::new();
            let live = store.restore(&mut held).await.unwrap();
            assert_eq!(live.len(), 1);
            assert_eq!(live[0].view, healthy.view);
            assert_eq!(held.len(), 1);
            assert_eq!(held[0].id.as_deref(), Some("sa_1"));
            assert_eq!(held[0].parent.as_ref(), Some(&view.parent_thread_id));
            assert_eq!(held[0].child, view.child_thread_id);
            assert_eq!(held[0].request, Some(Some("repeat".into())));
            let removed = sqlx::query(&format!(
                "DELETE FROM daemon_subagents WHERE hex({column})='FF'"
            ))
            .execute(&store.pool)
            .await
            .unwrap();
            assert_eq!(removed.rows_affected(), 1);
            store.upsert(&loaded[0]).await.unwrap();
        }
        store.remove("sa_2").await.unwrap();
        for bad in [r#""different""#, "null", "{"] {
            sqlx::query("UPDATE daemon_subagents SET request_json=?")
                .bind(bad)
                .execute(&store.pool)
                .await
                .unwrap();
            let mut held = Vec::new();
            assert!(store.restore(&mut held).await.unwrap().is_empty());
            assert_eq!(held.len(), 1);
            assert_eq!(held[0].alternate_request.as_deref(), Some("repeat"));
            assert_eq!(
                held[0].request,
                serde_json::from_str::<Option<String>>(bad).ok()
            );
        }
        store.upsert(&loaded[0]).await.unwrap();
        // A decodable record is just as dangerous when its view names
        // another child: terminal peer cleanup would discard that prompt.
        for parent_changed in [true, false] {
            let mut other = loaded[0].clone();
            if parent_changed {
                other.view.parent_thread_id = ThreadId::new("other-parent");
            } else {
                other.view.child_thread_id = Some(ThreadId::new("other-child"));
            }
            sqlx::query("UPDATE daemon_subagents SET record_json=?")
                .bind(serde_json::to_string(&other).unwrap())
                .execute(&store.pool)
                .await
                .unwrap();
            let mut held = Vec::new();
            assert!(store.restore(&mut held).await.unwrap().is_empty());
            assert_eq!(held.len(), 2);
            assert_eq!(held[0].parent.as_ref(), Some(&other.view.parent_thread_id));
            assert_eq!(held[0].child, other.view.child_thread_id);
            assert_eq!(held[1].id.as_deref(), Some(view.subagent_id.as_str()));
            assert_eq!(held[1].parent.as_ref(), Some(&view.parent_thread_id));
            assert_eq!(held[1].child, view.child_thread_id);
        }
        sqlx::query("UPDATE daemon_subagents SET record_json='{'")
            .execute(&store.pool)
            .await
            .unwrap();
        let mut held = Vec::new();
        assert!(store.restore(&mut held).await.unwrap().is_empty());
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].id.as_deref(), Some(view.subagent_id.as_str()));
        assert_eq!(held[0].parent.as_ref(), Some(&view.parent_thread_id));
        assert_eq!(held[0].child, view.child_thread_id);
        assert_eq!(held[0].request, Some(Some("repeat".into())));
        sqlx::query("UPDATE daemon_subagents SET request_json=NULL")
            .execute(&store.pool)
            .await
            .unwrap();
        held.clear();
        assert!(store.restore(&mut held).await.unwrap().is_empty());
        assert!(held[0].request.is_none());
        let mut cancelled = loaded[0].clone();
        cancelled.cancel_requested = true;
        cancelled.stop_owed = false;
        assert!(cancelled.pending_stop());
        cancelled.view.state = rein_protocol::SubagentState::Cancelled;
        assert!(!cancelled.pending_stop());
        cancelled.stop_owed = true;
        assert!(cancelled.pending_stop());
    }
}
