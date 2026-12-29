//! The small part of a wire event needed to find a window (ADR-300).
//!
//! Keep the existing (thread_id, seq) index. Its sequence is the key here,
//! so a backwards walk can read just that index and these small rows. No
//! index build over the wire log or rewrite of old tool output at startup.

use super::{JournalError, SqliteJournal};

/// Project the same fields for a new insert, an older row read before the
/// backfill reaches it, and the backfill itself. The detail thread comes
/// from the event, just as it does for a live subscription.
fn fields(row: &str) -> [String; 6] {
    let json = format!("{row}event_json");
    [
        format!("json_extract({json}, '$.type')"),
        format!("json_extract({json}, '$.turn_id')"),
        format!("json_extract({json}, '$.before_item_id')"),
        format!(
            "CASE WHEN json_extract({json}, '$.item.role') = 'user'
                       AND json_extract({json}, '$.item.kind') = 'message'
                  THEN json_extract({json}, '$.item.item_id') END"
        ),
        format!("json_extract({json}, '$.at') IS NOT NULL"),
        format!(
            "CASE WHEN json_extract({json}, '$.thread_id') IS NOT {row}thread_id
                  THEN json_extract({json}, '$.thread_id') END"
        ),
    ]
}

const NAMES: [&str; 6] = [
    "kind",
    "turn_id",
    "rewound",
    "prompt",
    "timed",
    "other_thread",
];

impl SqliteJournal {
    pub(super) async fn ensure_headers(&self) -> Result<(), JournalError> {
        sqlx::query(
            "CREATE TABLE IF NOT EXISTS daemon_event_headers (
                seq INTEGER PRIMARY KEY, kind TEXT, turn_id TEXT, rewound TEXT,
                prompt TEXT, timed INTEGER, other_thread TEXT
            )",
        )
        .execute(&self.pool)
        .await?;
        // Triggers keep headers atomic even for standalone wire appends,
        // imports and an older daemon using this same file.
        sqlx::query(&format!(
            "CREATE TRIGGER IF NOT EXISTS daemon_header_insert AFTER INSERT ON daemon_wire_events
             BEGIN
                 INSERT INTO daemon_event_headers (seq, {}) VALUES (NEW.seq, {});
             END",
            NAMES.join(", "),
            fields("NEW.").join(", ")
        ))
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "CREATE TRIGGER IF NOT EXISTS daemon_header_delete AFTER DELETE ON daemon_wire_events
             BEGIN DELETE FROM daemon_event_headers WHERE seq = OLD.seq; END",
        )
        .execute(&self.pool)
        .await?;
        // The log is immutable, but a repair must never leave stale tags.
        sqlx::query(
            "CREATE TRIGGER IF NOT EXISTS daemon_header_invalidate AFTER UPDATE OF event_json, thread_id ON daemon_wire_events
             BEGIN DELETE FROM daemon_event_headers WHERE seq = OLD.seq; END",
        ).execute(&self.pool).await?;
        let projection = NAMES
            .into_iter()
            .zip(fields("e."))
            .map(|(name, old)| {
                format!("CASE WHEN h.seq IS NULL THEN {old} ELSE h.{name} END AS {name}")
            })
            .collect::<Vec<_>>()
            .join(", ");
        // CASE is lazy. A NULL turn or rewind on a converted row is a real
        // absence, not a reason to load its body.
        sqlx::query(&format!(
            "CREATE VIEW IF NOT EXISTS daemon_wire_with_headers AS
             SELECT e.seq, e.thread_id, e.event_json, e.recorded_at, {projection}
               FROM daemon_wire_events e LEFT JOIN daemon_event_headers h ON h.seq = e.seq"
        ))
        .execute(&self.pool)
        .await?;
        sqlx::query(
            "INSERT OR IGNORE INTO daemon_journal_meta (key, value)
             VALUES ('headers_remaining', (SELECT COALESCE(MAX(seq), 0) FROM daemon_wire_events))",
        )
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// Work backwards so recently active threads benefit first. Discovery
    /// and parsing run on the reader. Only a bounded set of tags crosses to
    /// the writer, which checks that compaction hasn't removed their events.
    pub(super) async fn backfill_headers(&self) -> Result<bool, JournalError> {
        let through: i64 = sqlx::query_scalar(
            "SELECT CAST(value AS INTEGER) FROM daemon_journal_meta WHERE key = 'headers_remaining'",
        ).fetch_one(&self.reader).await?;
        if through <= 0 {
            return Ok(false);
        }
        let (next, batch): (i64, String) = sqlx::query_as(&format!(
            "SELECT COALESCE(MIN(seq) - 1, 0), json_group_array(json_array(seq, {}))
             FROM (SELECT seq, thread_id, event_json FROM daemon_wire_events
                   WHERE seq <= ? ORDER BY seq DESC LIMIT 256)",
            fields("").join(", ")
        ))
        .bind(through)
        .fetch_one(&self.reader)
        .await?;
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "INSERT OR IGNORE INTO daemon_event_headers (seq, kind, turn_id, rewound, prompt, timed, other_thread)
             SELECT e.seq, j.value ->> 1, j.value ->> 2, j.value ->> 3,
                    j.value ->> 4, j.value ->> 5, j.value ->> 6
             FROM json_each(?) j JOIN daemon_wire_events e ON e.seq = (j.value ->> 0)",
        ).bind(batch).execute(&mut *tx).await?;
        sqlx::query(
            "UPDATE daemon_journal_meta SET value = ?
             WHERE key = 'headers_remaining' AND CAST(value AS INTEGER) = ?",
        )
        .bind(next.to_string())
        .bind(through)
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        Ok(next > 0)
    }
}
