//! The small part of a wire event needed to find a window (ADR-300).
//!
//! Keep the existing (thread_id, seq) index. Its sequence is the key here,
//! so a backwards walk can read just that index and these small rows. No
//! index build over the wire log or rewrite of old tool output at startup.

use std::collections::{HashMap, HashSet};

use super::{Event, Item, JournalError, RewindCut, SqliteJournal, ThreadId, TurnId, TurnRead};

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
        // A repair can race the backfill. Give it the updated header
        // even if the old one was missing, so INSERT OR IGNORE below can
        // never put back tags read before the repair.
        sqlx::query(&format!(
            "CREATE TRIGGER IF NOT EXISTS daemon_header_update
             AFTER UPDATE OF event_json, thread_id, seq ON daemon_wire_events
             BEGIN
                 DELETE FROM daemon_event_headers WHERE seq = OLD.seq;
                 INSERT INTO daemon_event_headers (seq, {}) VALUES (NEW.seq, {});
             END",
            NAMES.join(", "),
            fields("NEW.").join(", ")
        ))
        .execute(&self.pool)
        .await?;
        // An early build deleted the header on repair. Left installed,
        // it could run after the new trigger and erase its replacement.
        sqlx::query("DROP TRIGGER IF EXISTS daemon_header_invalidate")
            .execute(&self.pool)
            .await?;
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
        let (next, batch) = self.header_batch(through).await?;
        self.save_header_batch(through, next, &batch).await?;
        Ok(next > 0)
    }

    async fn header_batch(&self, through: i64) -> Result<(i64, String), JournalError> {
        // Advance over the entire page, even if none of it parses. Leave
        // damaged events without a header so recovery still sees the error.
        Ok(sqlx::query_as(&format!(
            "SELECT COALESCE(MIN(seq) - 1, 0),
                    json_group_array(json_array(seq, {})) FILTER (WHERE json_valid(event_json))
             FROM (SELECT seq, thread_id, event_json FROM daemon_wire_events
                   WHERE seq <= ? ORDER BY seq DESC LIMIT 256)",
            fields("").join(", ")
        ))
        .bind(through)
        .fetch_one(&self.reader)
        .await?)
    }

    async fn save_header_batch(
        &self,
        through: i64,
        next: i64,
        batch: &str,
    ) -> Result<(), JournalError> {
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        sqlx::query(
            "INSERT OR IGNORE INTO daemon_event_headers (seq, kind, turn_id, rewound, prompt, timed, other_thread)
             SELECT e.seq, j.value ->> 1, j.value ->> 2, j.value ->> 3,
                    j.value ->> 4, j.value ->> 5, j.value ->> 6
             FROM json_each(?) j CROSS JOIN daemon_wire_events e ON e.seq = (j.value ->> 0)",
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
        Ok(())
    }

    /// Only the requested prompt needs its text and attachments. Its body
    /// and the order of prompts and cuts come from the same snapshot.
    pub(super) async fn prompt_history(
        &self,
        thread: &ThreadId,
        item: Option<&str>,
    ) -> Result<(Option<RewindCut>, HashSet<TurnId>), JournalError> {
        type Row = (
            Option<String>,
            Option<String>,
            Option<String>,
            Option<String>,
        );
        let rows: Vec<Row> = sqlx::query_as(
            "SELECT prompt, turn_id, rewound, CASE WHEN prompt = ?2 THEN event_json END
             FROM daemon_wire_with_headers
             WHERE thread_id = ?1 AND (kind = 'thread_rewound' OR
                 (kind = 'item_completed' AND prompt IS NOT NULL))
             ORDER BY seq",
        )
        .bind(thread.as_str())
        .bind(item)
        .fetch_all(&self.reader)
        .await?;
        let mut positions = HashMap::new();
        let mut cues = HashSet::new();
        let mut removed = HashSet::new();
        let mut live: Vec<(String, TurnId, bool, Option<String>)> = Vec::new();
        for (prompt, turn, rewound, body) in rows {
            if let (Some(id), Some(turn)) = (prompt, turn) {
                let turn = TurnId::new(turn);
                let cue = cues.insert(turn.clone());
                positions.entry(id.clone()).or_insert(live.len());
                live.push((id, turn, cue, body));
            } else if let Some(id) = rewound
                && let Some(&cut) = positions.get(&id)
            {
                for (id, turn, cue, _) in live.drain(cut..) {
                    // A later copy may share the id of a surviving prompt.
                    if positions.get(&id).is_some_and(|&at| at >= cut) {
                        positions.remove(&id);
                    }
                    if cue {
                        cues.remove(&turn);
                        removed.insert(turn);
                    }
                }
            }
        }
        let Some(&index) = item.and_then(|item| positions.get(item)) else {
            removed.retain(|turn| !cues.contains(turn));
            return Ok((None, removed));
        };
        let (id, turn, cue, body) = &live[index];
        let Some(body) = body else {
            return Ok((None, removed));
        };
        let Event::ItemCompleted {
            item:
                Item::Message {
                    item_id,
                    text,
                    attachments,
                    role: rein_protocol::MessageRole::User,
                },
            turn_id,
            at,
            ..
        } = super::owned_event(body, thread)?
        else {
            return Ok((None, removed));
        };
        if &turn_id != turn || &item_id != id {
            return Ok((None, removed));
        }
        let target = crate::rewind::LivePrompt {
            item_id,
            turn_id,
            cue: *cue,
            text,
            attachments,
            imported: at.is_some(),
        };
        let mut seen = HashSet::new();
        let turns = live
            .into_iter()
            .skip(index)
            .filter_map(|(_, turn, _, _)| seen.insert(turn.clone()).then_some(turn))
            .collect();
        Ok((
            Some(RewindCut {
                target,
                removed: turns,
            }),
            removed,
        ))
    }

    /// Pick the prefix by first appearance, not by completion. A queued
    /// prompt can precede the running turn's last reply, and a late update
    /// can still belong to an earlier turn. Read prompts, cuts, starts and
    /// ends on both sides for the same visibility and legacy queue fold.
    pub(super) async fn turn_rows(
        &self,
        thread: &ThreadId,
        read: TurnRead<'_>,
    ) -> Result<Vec<sqlx::sqlite::SqliteRow>, JournalError> {
        let through = match read {
            TurnRead::All => {
                return Ok(sqlx::query(
                    "SELECT seq, event_json, recorded_at FROM daemon_wire_events
                     WHERE thread_id = ? ORDER BY seq",
                )
                .bind(thread.as_str())
                .fetch_all(&self.reader)
                .await?);
            }
            TurnRead::Outline => {
                // Only the first detail and the first copied item can
                // affect turn order or forkability. Keep all the control
                // rows so an edit or an older queued prompt still wins.
                return Ok(sqlx::query(
                    "WITH tags AS MATERIALIZED (
                         SELECT seq, kind, turn_id, prompt, timed
                           FROM daemon_wire_with_headers WHERE thread_id = ?1
                     ), wanted AS (
                         SELECT seq FROM tags
                          WHERE kind IN ('turn_started','turn_completed','thread_rewound')
                             OR prompt IS NOT NULL
                         UNION
                         SELECT MIN(seq) FROM tags
                          WHERE kind IN ('message_delta','item_completed','tool_call','plan')
                          GROUP BY turn_id, kind = 'item_completed' AND timed
                     )
                     SELECT seq, recorded_at, turn_id, kind = 'item_completed' AND timed AS copied,
                            CASE WHEN kind IN ('turn_started','turn_completed','thread_rewound')
                                      OR prompt IS NOT NULL THEN event_json END AS event_json
                       FROM daemon_wire_with_headers WHERE seq IN (SELECT seq FROM wanted)
                      ORDER BY seq",
                )
                .bind(thread.as_str())
                .fetch_all(&self.reader)
                .await?);
            }
            TurnRead::Through(id) => id.as_str(),
        };
        let rows = sqlx::query(
            "WITH prefix AS (
                 SELECT DISTINCT turn_id FROM daemon_wire_with_headers
                  WHERE thread_id = ?1
                    AND seq <= (SELECT MIN(seq) FROM daemon_wire_with_headers
                                  WHERE thread_id = ?1 AND turn_id = ?2
                                    AND kind IN ('turn_started','turn_completed','message_delta',
                                                 'item_completed','tool_call','plan'))
                    AND turn_id IS NOT NULL
             )
             SELECT seq, recorded_at, turn_id, kind = 'item_completed' AND timed AS copied,
                    CASE WHEN kind IN ('turn_started','turn_completed','thread_rewound')
                               OR prompt IS NOT NULL
                               OR turn_id IN (SELECT turn_id FROM prefix)
                               OR kind IN ('system_notice','error','usage_limit_hit',
                                           'subagent_spawned','subagent_updated','subagent_finished')
                         THEN event_json END AS event_json
               FROM daemon_wire_with_headers
              WHERE thread_id = ?1 AND kind IN (
                    'turn_started','turn_completed','thread_rewound',
                    'message_delta','item_completed','tool_call','plan',
                    'system_notice','error','usage_limit_hit',
                    'subagent_spawned','subagent_updated','subagent_finished')
              ORDER BY seq",
        ).bind(thread.as_str()).bind(through).fetch_all(&self.reader).await?;
        Ok(rows)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::journal::Journal;

    #[tokio::test]
    async fn upgrading_replaces_the_old_header_invalidation_trigger() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        sqlx::query("CREATE TRIGGER daemon_header_invalidate AFTER UPDATE OF event_json, thread_id ON daemon_wire_events
             BEGIN DELETE FROM daemon_event_headers WHERE seq = OLD.seq; END")
            .execute(&journal.pool).await.unwrap();
        journal.ensure_headers().await.unwrap();
        let triggers: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_schema WHERE type = 'trigger'
               AND name IN ('daemon_header_invalidate', 'daemon_header_update')",
        )
        .fetch_all(&journal.reader)
        .await
        .unwrap();
        assert_eq!(triggers, ["daemon_header_update"]);
    }

    #[tokio::test]
    async fn cutting_a_later_copy_keeps_the_first_prompt_editable() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("copies");
        let prompt = |id: &str, turn: &str| Event::ItemCompleted {
            thread_id: thread.clone(),
            turn_id: TurnId::new(turn),
            item: Item::Message {
                item_id: id.into(),
                role: rein_protocol::MessageRole::User,
                text: turn.into(),
                attachments: Vec::new(),
            },
            at: None,
        };
        let rewind = |id: &str| Event::ThreadRewound {
            thread_id: thread.clone(),
            before_item_id: id.into(),
            files_restored: false,
            restore_id: None,
            at: chrono::Utc::now(),
        };
        let events = [
            prompt("a", "first"),
            prompt("b", "second"),
            prompt("a", "copy"),
            rewind("b"),
        ];
        journal.append_wire(&thread, &events).await.unwrap();
        let wire = journal.read_wire_since(&thread, 0).await.unwrap();
        let live = crate::rewind::live_prompts(&wire);
        let cut = journal.rewind_cut(&thread, "a").await.unwrap().unwrap();
        assert_eq!(cut.target, live[0]);
        assert_eq!(cut.removed, [TurnId::new("first")]);
        journal.append_wire(&thread, &[rewind("a")]).await.unwrap();
        assert!(
            journal
                .prompt_was_removed(&thread, &TurnId::new("first"))
                .await
                .unwrap()
        );
    }

    #[tokio::test]
    async fn unreadable_events_do_not_block_older_headers_or_disappear_from_replay() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        // Model an older wire table before today's triggers and expression
        // indexes, which would reject a malformed insert.
        sqlx::raw_sql(
            "DROP TABLE daemon_wire_events;
             CREATE TABLE daemon_wire_events (
                 seq INTEGER PRIMARY KEY, thread_id TEXT, event_json TEXT, recorded_at TEXT
             );
             WITH RECURSIVE rows(n) AS (VALUES(1) UNION ALL SELECT n+1 FROM rows WHERE n < 513)
             INSERT INTO daemon_wire_events
             SELECT n, CASE WHEN n IN (1, 513) THEN 'old' ELSE 'bad' END,
                    CASE WHEN n IN (1, 513)
                         THEN json_object('type', 'message_delta', 'thread_id', 'old',
                                          'turn_id', 't', 'item_id', 'reply', 'text', 'a')
                         ELSE '{broken' END, '2026-01-01T00:00:00Z' FROM rows;
             DELETE FROM daemon_journal_meta WHERE key = 'headers_remaining';",
        )
        .execute(&journal.pool)
        .await
        .unwrap();
        journal.ensure_headers().await.unwrap();
        assert!(journal.backfill_headers().await.unwrap());
        assert!(journal.backfill_headers().await.unwrap(), "all malformed");
        assert!(!journal.backfill_headers().await.unwrap());
        let sequences: Vec<i64> =
            sqlx::query_scalar("SELECT seq FROM daemon_event_headers ORDER BY seq")
                .fetch_all(&journal.reader)
                .await
                .unwrap();
        assert_eq!(sequences, [1, 513]);
        let damaged: i64 = sqlx::query_scalar(
            "SELECT count(*) FROM daemon_wire_events WHERE event_json = '{broken'",
        )
        .fetch_one(&journal.reader)
        .await
        .unwrap();
        assert_eq!(damaged, 511);
        let followed = crate::journal::FollowedThreads {
            threads: &HashSet::from([ThreadId::new("old")]),
            max_scanned: 600,
        };
        let gap = journal
            .global_gap(0, 513, 600, Some(followed))
            .await
            .unwrap();
        assert_eq!(gap.events, 2);
        let page = journal
            .read_wire_global_page(1, 513, 1, Some(followed))
            .await
            .unwrap();
        assert_eq!(page[0].seq, 513);
        assert!(matches!(
            journal.read_wire_since(&ThreadId::new("bad"), 0).await,
            Err(JournalError::Serialisation(_))
        ));
    }

    #[tokio::test]
    async fn a_repair_wins_over_a_backfill_that_already_read_the_old_event() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let thread = ThreadId::new("repair");
        let old = Event::MessageDelta {
            thread_id: thread.clone(),
            turn_id: TurnId::new("old"),
            item_id: "reply".into(),
            text: "text".into(),
        };
        let seq = journal.append_wire(&thread, &[old]).await.unwrap()[0] as i64;
        sqlx::query("DELETE FROM daemon_event_headers WHERE seq = ?")
            .bind(seq)
            .execute(&journal.pool)
            .await
            .unwrap();
        let (next, batch) = journal.header_batch(seq).await.unwrap();

        let repaired = Event::ThreadRewound {
            thread_id: thread.clone(),
            before_item_id: "cut".into(),
            files_restored: false,
            restore_id: None,
            at: chrono::Utc::now(),
        };
        sqlx::query("UPDATE daemon_wire_events SET event_json = ? WHERE seq = ?")
            .bind(serde_json::to_string(&repaired).unwrap())
            .bind(seq)
            .execute(&journal.pool)
            .await
            .unwrap();
        journal.save_header_batch(seq, next, &batch).await.unwrap();
        let header: (String, Option<String>, Option<String>) =
            sqlx::query_as("SELECT kind, turn_id, rewound FROM daemon_event_headers WHERE seq = ?")
                .bind(seq)
                .fetch_one(&journal.reader)
                .await
                .unwrap();
        assert_eq!(header, ("thread_rewound".into(), None, Some("cut".into())));
    }
}
