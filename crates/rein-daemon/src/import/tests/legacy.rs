//! Historical thread tables, independent of the current journal schema.
//! The daemon upgrades by column presence, not by a schema version number.

use super::*;

const FIRST_IMPORT: &str = "f0c2cbd94";
const RETIRED_SESSIONS: &str = "e99cd1e7e";

/// Each distinct CREATE TABLE from h4rn-daemon and rein-daemon, starting
/// with Phase 1b. Record the first commit, insertion position and definitions
/// so fixtures include the actual order, constraints and defaults.
fn thread_tables() -> impl Iterator<Item = (&'static str, String)> {
    const CHANGES: &[(&str, usize, &[&str])] = &[
        (
            "80e152abd",
            0,
            &[
                "thread_id TEXT PRIMARY KEY",
                "host TEXT NOT NULL",
                "harness TEXT NOT NULL",
                "title TEXT NOT NULL",
                "workspace_path TEXT NOT NULL",
                "model TEXT NOT NULL",
                "created_at TEXT NOT NULL",
                "usage_json TEXT NOT NULL",
                "resume_id TEXT",
            ],
        ),
        (
            "0e00d75a3",
            9,
            &[
                "runtime_mode TEXT NOT NULL DEFAULT 'approval_required'",
                "worktree_json TEXT",
            ],
        ),
        (
            "989a9725f",
            11,
            &["parent_thread_id TEXT", "subagent_id TEXT"],
        ),
        ("407922b71", 13, &["parked_json TEXT"]),
        (
            "dd211fec8",
            13,
            &["agent_id TEXT", "agent_fingerprint TEXT"],
        ),
        (
            "430a0a4d6",
            4,
            &["title_source TEXT NOT NULL DEFAULT 'prompt'"],
        ),
        (
            "9499cd436",
            11,
            &["reasoning_effort TEXT", "fast INTEGER NOT NULL DEFAULT 0"],
        ),
        (FIRST_IMPORT, 19, &["imported_json TEXT"]),
        (
            "c31077b8b",
            19,
            &[
                "queued_json TEXT NOT NULL DEFAULT '[]'",
                "claimed_json TEXT NOT NULL DEFAULT '[]'",
            ],
        ),
        (
            "85d12fd38",
            20,
            &[
                "handoff_pending INTEGER NOT NULL DEFAULT 0",
                "switch_generation INTEGER NOT NULL DEFAULT 0",
            ],
        ),
        ("b3213d7d1", 20, &["forked_json TEXT"]),
        (
            "afc54de3a",
            20,
            &[
                "rewind_json TEXT",
                "worktree_identity_json TEXT",
                "provider_turns_json TEXT",
            ],
        ),
        (
            "c0bc79ad2",
            13,
            &[
                "model_fast_json TEXT NOT NULL DEFAULT '{}'",
                "advertised_models_json TEXT NOT NULL DEFAULT '[]'",
            ],
        ),
        (
            "6a5455fde",
            28,
            &["chat INTEGER NOT NULL DEFAULT 0", "start_id TEXT"],
        ),
        ("bc72a8660", 30, &["context_json TEXT"]),
        (
            "348f2332a",
            31,
            &["reported_model TEXT", "effort_named INTEGER"],
        ),
        ("eff62f231", 33, &["restart_json TEXT"]),
        (
            "f823da418",
            36,
            &[
                "previous_harnesses_json TEXT NOT NULL DEFAULT '[]'",
                "side_chat_of TEXT",
            ],
        ),
        ("24a5ca739", 38, &["group_json TEXT"]),
        (
            "8ae56e7c6",
            39,
            &["goal_json TEXT", "goal_controls_json TEXT"],
        ),
        ("6b0d77723", 38, &["moves_json TEXT"]),
        ("b3416cdaf", 42, &["instructions_json TEXT"]),
        ("505f785e5", 43, &["checkout_json TEXT"]),
        (
            "9cdc0c2ec",
            44,
            &["on_pull_request INTEGER NOT NULL DEFAULT 0"],
        ),
        (RETIRED_SESSIONS, 45, &[]),
    ];
    let mut columns = Vec::new();
    CHANGES.iter().map(move |&(commit, position, added)| {
        if commit == "85d12fd38" {
            // imported_json moved in front of queued_json and claimed_json.
            columns[19..].rotate_right(1);
        }
        columns.splice(position..position, added.iter().copied());
        (
            commit,
            format!("CREATE TABLE daemon_threads ({})", columns.join(", ")),
        )
    })
}

pub(super) async fn create_import_threads(pool: &sqlx::SqlitePool) {
    let (_, sql) = thread_tables()
        .find(|(version, _)| *version == FIRST_IMPORT)
        .unwrap();
    sqlx::query(&sql).execute(pool).await.unwrap();
}

#[tokio::test]
async fn ownership_survives_opening_every_historical_thread_layout() {
    let dir = tempfile::tempdir().unwrap();
    for (version, sql) in thread_tables() {
        let path = dir.path().join(format!("{version}.db"));
        let pool = sqlx::SqlitePool::connect_with(
            sqlx::sqlite::SqliteConnectOptions::new()
                .filename(&path)
                .create_if_missing(true),
        )
        .await
        .unwrap();
        sqlx::query(&sql).execute(&pool).await.unwrap();
        sqlx::query(
            "INSERT INTO daemon_threads
             (thread_id, host, harness, title, workspace_path, model, created_at, usage_json, resume_id)
             VALUES ('th_old', 'host_local', 'claude_code', 'old', '/tmp/work', 'm',
                     '2026-01-01T00:00:00Z', '{}', 'live')",
        )
        .execute(&pool)
        .await
        .unwrap();
        if version == RETIRED_SESSIONS {
            sqlx::query(
                "CREATE TABLE daemon_retired_sessions (
                    harness TEXT NOT NULL, resume_id TEXT NOT NULL, PRIMARY KEY (harness, resume_id)
                )",
            )
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query(
                "CREATE TRIGGER daemon_retire_session
                 AFTER UPDATE OF harness, resume_id ON daemon_threads
                 WHEN OLD.resume_id IS NOT NULL AND OLD.harness IN ('claude_code', 'codex')
                   AND (OLD.harness IS NOT NEW.harness OR OLD.resume_id IS NOT NEW.resume_id)
                 BEGIN
                   INSERT INTO daemon_retired_sessions (harness, resume_id)
                   VALUES (OLD.harness, OLD.resume_id) ON CONFLICT DO NOTHING;
                 END",
            )
            .execute(&pool)
            .await
            .unwrap();
            sqlx::query("INSERT INTO daemon_retired_sessions VALUES ('codex', 'retired')")
                .execute(&pool)
                .await
                .unwrap();
        }
        pool.close().await;
        let journal = SqliteJournal::connect(&path)
            .await
            .unwrap_or_else(|e| panic!("{version}: {e}"));
        let mut rows = journal.list_threads().await.unwrap();
        assert_eq!(rows.len(), 1, "{version}");
        let thread = &mut rows[0];
        assert_eq!(thread.resume_id.as_deref(), Some("live"), "{version}");
        assert!(
            journal
                .owns_session(ImportSource::ClaudeCode, "live")
                .await
                .unwrap(),
            "{version}"
        );
        assert!(
            !journal
                .owns_session(ImportSource::Codex, "live")
                .await
                .unwrap(),
            "{version}"
        );
        thread.resume_id = None;
        journal.upsert_thread(thread).await.unwrap();
        drop(journal);
        let reopened = SqliteJournal::connect(&path).await.unwrap();
        assert!(
            reopened
                .owns_session(ImportSource::ClaudeCode, "live")
                .await
                .unwrap(),
            "{version}"
        );
        assert_eq!(
            reopened
                .owns_session(ImportSource::Codex, "retired")
                .await
                .unwrap(),
            version == RETIRED_SESSIONS,
            "{version}"
        );
    }
}
