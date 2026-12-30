//! What keeps a journal of any age quick to open and small on disk (ADR-263):
//! stored lifecycle states, the superseded rows of tool calls, reads that start
//! at the end of a thread, and the space deleted rows leave behind.
//!
//! The lifecycle log itself is never cut: a stored state is only a shortcut
//! past it, checked before it is used, and a full replay is always possible.

use std::collections::{HashMap, HashSet};
use std::sync::atomic::Ordering;

use chrono::{DateTime, Utc};
use futures::TryStreamExt;
use rein_core::{FOLD_VERSION, StoreSpace, ThreadEvent, ThreadState};
use rein_protocol::{Event, Item, MessageRole, ThreadId, TurnId};
use sqlx::Row;

use super::{
    Journal, JournalError, SqliteJournal, ToolCallCompaction, WireEvent, WriteCounts, fingerprint,
};

/// Lifecycle events a thread gains before the background pass folds them into
/// its stored state, so a start replays at most about this many per thread
/// (plus what ten minutes of work added).
const LIFECYCLE_REPLAY_EVENTS: i64 = 256;

/// Journal positions one [`Journal::compact_tool_calls`] batch looks at. Each
/// batch is one short write transaction on the journal's only writer.
const TOOL_CALL_SPAN: i64 = 10_000;

/// Where [`Journal::compact_tool_calls`] stopped, in `daemon_journal_meta`.
const TOOL_CALLS_COMPACTED_THROUGH: &str = "tool_calls_compacted_through";

/// The optional facts a tool-call row holds, one bit each. A superseded row
/// with a fact the finished one lacks is kept: a client carries an edit's
/// `stats` over from an earlier row, and an MCP App is looked up in any row.
const TOOL_CALL_HOLDS: &str = "(
    (COALESCE(json_type(event_json, '$.tool_call.input'), 'null') <> 'null') * 1
  + (COALESCE(json_type(event_json, '$.tool_call.output'), 'null') <> 'null') * 2
  + (COALESCE(json_type(event_json, '$.tool_call.stats'), 'null') <> 'null') * 4
  + (COALESCE(json_type(event_json, '$.tool_call.mcp_app'), 'null') <> 'null') * 8
  + (COALESCE(json_type(event_json, '$.tool_call.is_command'), 'null') <> 'null') * 16)";

/// Free pages one [`SqliteJournal::release_pages`] call gives back at most
/// (8 MB of 4 KB pages), and the free pages it leaves for the rows to come.
const RELEASED_PAGES: u64 = 2_000;
const KEPT_FREE_PAGES: u64 = 4_096;

impl JournalError {
    /// Isolate a bad value, never a failed query or a missing table.
    pub(crate) fn is_damaged_row(&self) -> bool {
        matches!(
            self,
            Self::Serialisation(_)
                | Self::Database(sqlx::Error::ColumnDecode { .. })
                | Self::Store(
                    rein_core::StoreError::Serialisation(_)
                        | rein_core::StoreError::InvalidTimestamp { .. }
                        | rein_core::StoreError::Database(sqlx::Error::ColumnDecode { .. })
                )
        )
    }
}

/// These fields decide whether and what to send after a restart. An absent
/// optional column value on an old row is safe, a decoding failure is not.
pub(super) struct Recovery {
    pub parked: Option<super::ParkedPrompt>,
    pub queued: Vec<super::StoredQueuedMessage>,
    pub claimed: Vec<super::QueuedClaim>,
    pub pending_rewind: Option<rein_protocol::PendingRewind>,
    pub restart: super::RestartRecord,
    pub moves: super::ThreadMoves,
    pub goal: Option<rein_protocol::ThreadGoal>,
    pub goal_controls: Vec<super::StoredQueuedMessage>,
}

impl Recovery {
    pub(super) fn decode(row: &sqlx::sqlite::SqliteRow) -> Result<Self, JournalError> {
        fn read<T: serde::de::DeserializeOwned + Default>(
            row: &sqlx::sqlite::SqliteRow,
            field: &str,
        ) -> Result<T, JournalError> {
            Ok(row
                .try_get::<Option<&str>, _>(field)?
                .map(serde_json::from_str)
                .transpose()?
                .unwrap_or_default())
        }
        Ok(Self {
            parked: read(row, "parked_json")?,
            queued: serde_json::from_str(row.try_get("queued_json")?)?,
            claimed: serde_json::from_str(row.try_get("claimed_json")?)?,
            pending_rewind: read(row, "rewind_json")?,
            restart: read(row, "restart_json")?,
            moves: read(row, "moves_json")?,
            goal: read(row, "goal_json")?,
            goal_controls: read(row, "goal_controls_json")?,
        })
    }
}

/// A thread's lifecycle log, folded.
struct LifecycleFold {
    state: ThreadState,
    /// The last event folded in (0 for an empty log).
    through: i64,
    /// That event as stored.
    last: String,
}

impl LifecycleFold {
    fn apply(
        mut self,
        rows: impl IntoIterator<Item = (i64, String)>,
    ) -> Result<Self, JournalError> {
        for (seq, json) in rows {
            let event = ThreadEvent::from_stored(&json)?;
            self.state = self.state.apply(&event);
            self.through = seq;
            self.last = json;
        }
        Ok(self)
    }
}

/// What [`SqliteJournal::resume_fold`] found.
enum Resumed {
    /// The thread has no stored state.
    Nothing,
    /// It has one that does not fit its log or these rules.
    Misfit,
    Fold(Box<LifecycleFold>),
}

/// What a stored state is checked against before it is used: the rules that
/// folded it, the thread, and the exact event it ends at. Anything else (a
/// newer or older rein's fold, a damaged row, a log that was replaced under
/// it) gives another mark.
fn lifecycle_mark(thread_id: &ThreadId, through: i64, last: &str, state_json: &str) -> String {
    fingerprint(&(FOLD_VERSION, thread_id.as_str(), through, last, state_json))
        .iter()
        .map(|byte| format!("{byte:02x}"))
        .collect()
}

/// The turns the rewinds among `events` (one thread's, oldest first) removed:
/// the turn of the message each one names and every turn first seen after it,
/// as [`Journal::read_journaled_turns`] cuts them.
pub(super) fn rewound_turns<'a>(events: impl IntoIterator<Item = &'a Event>) -> HashSet<TurnId> {
    let mut live: Vec<&TurnId> = Vec::new();
    // Where each turn of `live` sits in it. A cut only takes turns off the
    // end, so the places of the others stand.
    let mut places: HashMap<&TurnId, usize> = HashMap::new();
    let mut prompts: HashMap<&str, &TurnId> = HashMap::new();
    let mut removed: HashSet<TurnId> = HashSet::new();
    for event in events {
        match event {
            Event::TurnStarted { turn_id, .. } | Event::ItemCompleted { turn_id, .. } => {
                if removed.contains(turn_id) {
                    continue;
                }
                places.entry(turn_id).or_insert_with(|| {
                    live.push(turn_id);
                    live.len() - 1
                });
                if let Event::ItemCompleted {
                    item:
                        Item::Message {
                            item_id,
                            role: MessageRole::User,
                            ..
                        },
                    ..
                } = event
                {
                    prompts.entry(item_id.as_str()).or_insert(turn_id);
                }
            }
            Event::ThreadRewound { before_item_id, .. } => {
                let cut = prompts
                    .get(before_item_id.as_str())
                    .and_then(|turn| places.get(turn).copied());
                if let Some(cut) = cut {
                    for turn in live.drain(cut..) {
                        places.remove(turn);
                        removed.insert(turn.clone());
                    }
                }
            }
            _ => {}
        }
    }
    removed
}

/// A failed upgrade leaves the global marker open. Only the rows whose
/// lifecycle writes succeeded under this same anchor can use ordinary restore.
pub(crate) async fn migrated_threads(
    pool: &sqlx::SqlitePool,
    anchor: DateTime<Utc>,
) -> Result<HashSet<ThreadId>, JournalError> {
    let saved: Option<String> = sqlx::query_scalar(
        "SELECT value FROM daemon_journal_meta WHERE key='lifecycle_v2_progress'",
    )
    .fetch_optional(pool)
    .await?;
    Ok(saved
        .and_then(|json| serde_json::from_str::<(DateTime<Utc>, HashSet<ThreadId>)>(&json).ok())
        .filter(|(at, _)| *at == anchor)
        .map(|(_, ids)| ids)
        .unwrap_or_default())
}

pub(crate) async fn save_migrated_threads(
    pool: &sqlx::SqlitePool,
    anchor: DateTime<Utc>,
    completed: &HashSet<ThreadId>,
) -> Result<(), JournalError> {
    sqlx::query(
        "INSERT OR REPLACE INTO daemon_journal_meta(key,value) VALUES('lifecycle_v2_progress',?)",
    )
    .bind(serde_json::to_string(&(anchor, completed))?)
    .execute(pool)
    .await?;
    Ok(())
}

/// Read snapshots and ordered log tails in bounded groups on startup. A
/// misfit or undecodable row goes through the ordinary single-thread path,
/// including its replay, snapshot repair and quarantine decisions.
pub(crate) async fn restore_states(
    reader: &sqlx::SqlitePool,
    threads: &[super::ThreadMeta],
    only: Option<&HashSet<ThreadId>>,
) -> Result<HashMap<ThreadId, ThreadState>, JournalError> {
    let threads: Vec<_> = threads
        .iter()
        .filter(|meta| only.is_none_or(|ids| ids.contains(&meta.thread_id)))
        .collect();
    let mut states = HashMap::with_capacity(threads.len());
    for batch in threads.chunks(64) {
        let ids: Vec<_> = batch.iter().map(|meta| meta.thread_id.as_str()).collect();
        let rows = sqlx::query(
            "SELECT ids.key AS slot, s.through_seq, s.state_json, s.mark, e.event_json
               FROM json_each(?) AS ids
               LEFT JOIN daemon_lifecycle_states AS s ON s.thread_id = ids.value
               LEFT JOIN thread_events AS e ON e.thread_id = ids.value AND e.seq = s.through_seq",
        )
        .bind(serde_json::to_string(&ids)?)
        .fetch_all(reader)
        .await?;
        let mut tails = Vec::with_capacity(batch.len());
        let mut folds = Vec::with_capacity(batch.len());
        for row in rows {
            let meta = &batch[row.try_get::<i64, _>("slot")? as usize];
            let id = &meta.thread_id;
            let (through, state) = match row.try_get::<Option<i64>, _>("through_seq") {
                Ok(None) => (-1, ThreadState::new(meta.created_at)),
                Ok(Some(through)) => {
                    let (Ok(last), Ok(json), Ok(mark)) = (
                        row.try_get::<&str, _>("event_json"),
                        row.try_get::<&str, _>("state_json"),
                        row.try_get::<&str, _>("mark"),
                    ) else {
                        continue;
                    };
                    if mark != lifecycle_mark(id, through, last, json) {
                        continue;
                    }
                    let Ok(state) = serde_json::from_str::<ThreadState>(json) else {
                        continue;
                    };
                    if state.created_at != meta.created_at {
                        continue;
                    }
                    (through, state)
                }
                Err(_) => continue,
            };
            tails.push((id.as_str(), through));
            folds.push((id, Some(state)));
        }
        // A missing snapshot can put an entire old log in this batch.
        // Fold rows as they arrive instead of retaining 64 logs together.
        let mut rows = sqlx::query(
            "SELECT ids.key AS slot, e.event_json FROM json_each(?) AS ids
               CROSS JOIN thread_events AS e
              WHERE e.thread_id = json_extract(ids.value, '$[0]')
                AND e.seq > json_extract(ids.value, '$[1]')
              ORDER BY ids.key, e.seq",
        )
        .bind(serde_json::to_string(&tails)?)
        .fetch(reader);
        while let Some(row) = rows.try_next().await? {
            let (_, fold) = &mut folds[row.try_get::<i64, _>("slot")? as usize];
            if let Some(state) = fold.take()
                && let Ok(json) = row.try_get::<&str, _>("event_json")
                && let Ok(event) = ThreadEvent::from_stored(json)
            {
                *fold = Some(state.apply(&event));
            }
        }
        states.extend(
            folds
                .into_iter()
                .filter_map(|(id, fold)| Some((id.clone(), fold?))),
        );
    }
    Ok(states)
}

pub(crate) async fn native_threads(
    reader: &sqlx::SqlitePool,
) -> Result<HashSet<ThreadId>, JournalError> {
    let ids: Vec<String> = sqlx::query_scalar(
        "SELECT DISTINCT thread_id FROM daemon_wire_events
          WHERE json_extract(event_json, '$.type') = 'native_subagent_updated'",
    )
    .fetch_all(reader)
    .await?;
    Ok(ids.into_iter().map(ThreadId::new).collect())
}

impl SqliteJournal {
    /// A thread's lifecycle events from `from` on, as stored.
    async fn lifecycle_rows(
        &self,
        thread_id: &ThreadId,
        from: i64,
    ) -> Result<Vec<(i64, String)>, JournalError> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT seq, event_json FROM thread_events
              WHERE thread_id = ? AND seq >= ? ORDER BY seq ASC",
        )
        .bind(thread_id.as_str())
        .bind(from)
        .fetch_all(&self.reader)
        .await?;
        #[cfg(test)]
        self.lifecycle_rows_read
            .fetch_add(rows.len(), Ordering::SeqCst);
        Ok(rows)
    }

    /// The fold from the thread's stored state and the events after it.
    async fn resume_fold(
        &self,
        thread_id: &ThreadId,
        created_at: DateTime<Utc>,
    ) -> Result<Resumed, JournalError> {
        let stored: Option<(i64, String, String)> = sqlx::query_as(
            "SELECT through_seq, state_json, mark FROM daemon_lifecycle_states
              WHERE thread_id = ?",
        )
        .bind(thread_id.as_str())
        .fetch_optional(&self.reader)
        .await?;
        let Some((through, state_json, mark)) = stored else {
            return Ok(Resumed::Nothing);
        };
        // The event the state ends at is read with the ones after it, so the
        // state is checked against the log it is used with.
        let mut rows = self.lifecycle_rows(thread_id, through).await?.into_iter();
        let Some((seq, last)) = rows.next() else {
            return Ok(Resumed::Misfit);
        };
        if seq != through || mark != lifecycle_mark(thread_id, through, &last, &state_json) {
            return Ok(Resumed::Misfit);
        }
        let state: ThreadState = serde_json::from_str(&state_json)?;
        if state.created_at != created_at {
            return Ok(Resumed::Misfit);
        }
        LifecycleFold {
            state,
            through,
            last,
        }
        .apply(rows)
        .map(|fold| Resumed::Fold(Box::new(fold)))
    }

    /// The thread's lifecycle log folded whole.
    async fn replay_fold(
        &self,
        thread_id: &ThreadId,
        created_at: DateTime<Utc>,
    ) -> Result<LifecycleFold, JournalError> {
        LifecycleFold {
            state: ThreadState::new(created_at),
            through: 0,
            last: String::new(),
        }
        .apply(self.lifecycle_rows(thread_id, 0).await?)
    }

    /// [`Journal::read_lifecycle`]: from the stored state when it fits the
    /// log, and by the full replay in every other case.
    pub(super) async fn lifecycle_state(
        &self,
        thread_id: &ThreadId,
        created_at: DateTime<Utc>,
    ) -> Result<ThreadState, JournalError> {
        let misfit = match self.resume_fold(thread_id, created_at).await {
            Ok(Resumed::Fold(fold)) => return Ok(fold.state),
            Ok(Resumed::Nothing) => false,
            Ok(Resumed::Misfit) => true,
            Err(error) if !error.is_damaged_row() => return Err(error),
            Err(error) => {
                tracing::warn!(%error, %thread_id, "could not use a stored thread state; replaying its whole log");
                true
            }
        };
        let fold = self.replay_fold(thread_id, created_at).await?;
        // Dropped, so the next background pass stores the state again.
        if misfit
            && let Err(error) =
                sqlx::query("DELETE FROM daemon_lifecycle_states WHERE thread_id = ?")
                    .bind(thread_id.as_str())
                    .execute(&self.pool)
                    .await
        {
            tracing::debug!(%error, %thread_id, "could not drop a stored thread state");
        }
        Ok(fold.state)
    }

    /// [`Journal::lifecycle_states_due`]: one index lookup per thread.
    pub(super) async fn due_lifecycle_states(&self) -> Result<Vec<ThreadId>, JournalError> {
        let due: Vec<String> = sqlx::query_scalar(
            "SELECT thread_id FROM (
                 SELECT threads.thread_id AS thread_id,
                        (SELECT MAX(events.seq) FROM thread_events AS events
                          WHERE events.thread_id = threads.thread_id) AS head,
                        COALESCE((SELECT states.through_seq
                                    FROM daemon_lifecycle_states AS states
                                   WHERE states.thread_id = threads.thread_id), 0) AS through
                   FROM daemon_threads AS threads)
              WHERE head - through >= ?",
        )
        .bind(LIFECYCLE_REPLAY_EVENTS)
        .fetch_all(&self.reader)
        .await?;
        Ok(due.into_iter().map(ThreadId::new).collect())
    }

    /// [`Journal::store_lifecycle_state`]. One statement: a crash leaves the
    /// state that was stored before, or none, and both still replay.
    pub(super) async fn save_lifecycle_state(
        &self,
        thread_id: &ThreadId,
    ) -> Result<(), JournalError> {
        let created_at: Option<String> =
            sqlx::query_scalar("SELECT created_at FROM daemon_threads WHERE thread_id = ?")
                .bind(thread_id.as_str())
                .fetch_optional(&self.reader)
                .await?;
        let Some(created_at) = created_at
            .as_deref()
            .and_then(|at| DateTime::parse_from_rfc3339(at).ok())
            .map(|at| at.with_timezone(&Utc))
        else {
            return Ok(());
        };
        let fold = match self.resume_fold(thread_id, created_at).await {
            Ok(Resumed::Fold(fold)) => *fold,
            Ok(Resumed::Nothing | Resumed::Misfit) | Err(_) => {
                self.replay_fold(thread_id, created_at).await?
            }
        };
        if fold.through == 0 {
            return Ok(());
        }
        let state_json = serde_json::to_string(&fold.state)?;
        sqlx::query(
            "INSERT INTO daemon_lifecycle_states (thread_id, through_seq, state_json, mark)
             VALUES (?, ?, ?, ?)
             ON CONFLICT(thread_id) DO UPDATE SET
                 through_seq = excluded.through_seq,
                 state_json = excluded.state_json,
                 mark = excluded.mark",
        )
        .bind(thread_id.as_str())
        .bind(fold.through)
        .bind(&state_json)
        .bind(lifecycle_mark(
            thread_id,
            fold.through,
            &fold.last,
            &state_json,
        ))
        .execute(&self.pool)
        .await?;
        Ok(())
    }

    /// When the thread's host was lost, oldest first.
    pub(super) async fn host_losses(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Vec<DateTime<Utc>>, JournalError> {
        let rows: Vec<String> = sqlx::query_scalar(
            "SELECT event_json FROM thread_events
              WHERE thread_id = ? AND json_extract(event_json, '$.type') = 'host_lost'
              ORDER BY seq ASC",
        )
        .bind(thread_id.as_str())
        .fetch_all(&self.reader)
        .await?;
        let mut losses = Vec::with_capacity(rows.len());
        for json in rows {
            if let ThreadEvent::HostLost { at } = serde_json::from_str(&json)? {
                losses.push(at);
            }
        }
        Ok(losses)
    }

    /// Builds the index [`Self::drop_superseded_tool_calls`] finds a call's
    /// rows through, on first use and in the background, like the delta index.
    async fn ensure_tool_call_index(&self) -> Result<(), JournalError> {
        if self.tool_call_index.load(Ordering::Acquire) {
            return Ok(());
        }
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_wire_events_tool_calls
             ON daemon_wire_events
                (thread_id, json_extract(event_json, '$.tool_call.tool_call_id'), seq)
             WHERE json_extract(event_json, '$.type') = 'tool_call'",
        )
        .execute(&self.pool)
        .await?;
        self.tool_call_index.store(true, Ordering::Release);
        Ok(())
    }

    /// Where the tool-call walk goes on from.
    async fn tool_call_cursor(conn: &mut sqlx::SqliteConnection) -> Result<i64, JournalError> {
        let value: Option<String> =
            sqlx::query_scalar("SELECT value FROM daemon_journal_meta WHERE key = ?")
                .bind(TOOL_CALLS_COMPACTED_THROUGH)
                .fetch_optional(conn)
                .await?;
        Ok(value.and_then(|value| value.parse().ok()).unwrap_or(0))
    }

    /// One batch of [`Journal::compact_tool_calls`].
    pub(super) async fn drop_superseded_tool_calls(
        &self,
        through: u64,
    ) -> Result<ToolCallCompaction, JournalError> {
        self.ensure_tool_call_index().await?;
        let through = i64::try_from(through).unwrap_or(i64::MAX);
        // The finished calls are looked up before the write transaction, so
        // the writer waits only for the deletes. Nothing ever changes or
        // removes a finished call's row.
        let (after, upto, finished) = {
            let mut conn = self.reader.acquire().await?;
            let after = Self::tool_call_cursor(&mut conn).await?;
            if after >= through {
                return Ok(ToolCallCompaction::default());
            }
            let upto = through.min(after.saturating_add(TOOL_CALL_SPAN));
            // `NOT INDEXED` still walks the sequence, which is the row's key.
            let select = format!(
                "SELECT seq, thread_id, event_json, {TOOL_CALL_HOLDS} AS holds
                   FROM daemon_wire_events NOT INDEXED
                  WHERE seq > ?1 AND seq <= ?2
                    AND json_extract(event_json, '$.type') = 'tool_call'
                    AND json_extract(event_json, '$.tool_call.status') <> 'running'
                  ORDER BY seq"
            );
            let mut rows = sqlx::query(&select)
                .bind(after)
                .bind(upto)
                .fetch(&mut *conn);
            let mut finished = Vec::new();
            while let Some(row) = rows.try_next().await? {
                // A malformed final card cannot replace readable progress.
                // Drop the payload before taking the writer.
                if let Some(Event::ToolCall {
                    thread_id,
                    turn_id,
                    tool_call,
                }) = row
                    .try_get::<&str, _>("event_json")
                    .ok()
                    .and_then(|json| serde_json::from_str::<Event>(json).ok())
                    && thread_id.as_str() == row.try_get::<&str, _>("thread_id")?
                    && tool_call.status != rein_protocol::ToolCallStatus::Running
                {
                    finished.push((
                        thread_id,
                        turn_id,
                        tool_call.tool_call_id,
                        row.try_get::<i64, _>("seq")?,
                        row.try_get::<i64, _>("holds")?,
                    ));
                }
            }
            (after, upto, finished)
        };

        // Dropped without its commit (a crash, an error, a cancelled task),
        // the transaction rolls back: rows and cursor move together or not at
        // all.
        let mut tx = self.pool.begin_with("BEGIN IMMEDIATE").await?;
        if Self::tool_call_cursor(&mut tx).await? != after {
            // Another daemon on this journal walked the stretch meanwhile.
            return Ok(ToolCallCompaction::default());
        }
        let delete = format!(
            "DELETE FROM daemon_wire_events WHERE seq IN (
                 SELECT seq FROM (
                     SELECT seq, event_json
                       FROM daemon_wire_events INDEXED BY idx_daemon_wire_events_tool_calls
                      WHERE thread_id = ?1
                        AND json_extract(event_json, '$.tool_call.tool_call_id') = ?2
                        AND json_extract(event_json, '$.type') = 'tool_call'
                        AND seq < ?3
                        AND json_extract(event_json, '$.turn_id') = ?4
                      ORDER BY seq
                      LIMIT -1 OFFSET 1)
                  WHERE json_extract(event_json, '$.tool_call.status') = 'running'
                    AND ({TOOL_CALL_HOLDS} & ~?5) = 0)"
        );
        let mut removed = 0;
        let held = self.compaction_holds();
        for (thread_id, turn_id, call_id, seq, holds) in finished {
            if held.contains(&thread_id) {
                continue;
            }
            removed += sqlx::query(&delete)
                .bind(thread_id.as_str())
                .bind(call_id)
                .bind(seq)
                .bind(turn_id.as_str())
                .bind(holds)
                .execute(&mut *tx)
                .await?
                .rows_affected();
        }
        sqlx::query(
            "INSERT INTO daemon_journal_meta (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
        )
        .bind(TOOL_CALLS_COMPACTED_THROUGH)
        .bind(upto.to_string())
        .execute(&mut *tx)
        .await?;
        tx.commit().await?;
        WriteCounts::add(&self.counts.pruned_wire_events, removed);
        Ok(ToolCallCompaction {
            removed,
            more: upto < through,
        })
    }

    /// The lowest row that asked one of these cards, walking back from the
    /// thread's end: an open card normally sits there, and the walk stops at
    /// the last one found instead of parsing the thread from its start.
    pub(super) async fn lowest_open_card(
        &self,
        thread_id: &ThreadId,
        approvals: &[String],
        secrets: &[String],
    ) -> Result<Option<u64>, JournalError> {
        let mut approvals: HashSet<&str> = approvals.iter().map(String::as_str).collect();
        let mut secrets: HashSet<&str> = secrets.iter().map(String::as_str).collect();
        let mut below = i64::MAX;
        let mut lowest = None;
        while !approvals.is_empty() || !secrets.is_empty() {
            let rows = sqlx::query(
                "SELECT seq,
                        json_extract(event_json, '$.approval_id') AS approval_id,
                        json_extract(event_json, '$.request.request_id') AS request_id
                   FROM daemon_wire_events INDEXED BY idx_daemon_wire_events_thread_seq
                  WHERE thread_id = ?1 AND seq < ?2
                    AND ((json_extract(event_json, '$.type') = 'approval_requested'
                          AND json_extract(event_json, '$.approval_id')
                              IN (SELECT value FROM json_each(?3)))
                      OR (json_extract(event_json, '$.type') = 'secret_requested'
                          AND json_extract(event_json, '$.request.request_id')
                              IN (SELECT value FROM json_each(?4))))
                  ORDER BY seq DESC
                  LIMIT ?5",
            )
            .bind(thread_id.as_str())
            .bind(below)
            .bind(serde_json::to_string(&approvals)?)
            .bind(serde_json::to_string(&secrets)?)
            .bind(i64::try_from(approvals.len() + secrets.len()).unwrap_or(i64::MAX))
            .fetch_all(&self.reader)
            .await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                below = row.try_get("seq")?;
                let approval: Option<String> = row.try_get("approval_id")?;
                let secret: Option<String> = row.try_get("request_id")?;
                if approval.is_some_and(|id| approvals.remove(id.as_str()))
                    || secret.is_some_and(|id| secrets.remove(id.as_str()))
                {
                    lowest = u64::try_from(below).ok();
                }
            }
        }
        Ok(lowest)
    }

    /// The rows below `below` that hold the guest messages in `waiting`,
    /// oldest first, found walking back from the thread's end like
    /// [`Self::lowest_open_card`].
    pub(super) async fn waiting_guest_rows(
        &self,
        thread_id: &ThreadId,
        below: u64,
        waiting: &[String],
    ) -> Result<Vec<WireEvent>, JournalError> {
        let mut waiting: HashSet<&str> = waiting.iter().map(String::as_str).collect();
        let mut from = i64::MAX;
        let mut events = Vec::new();
        while !waiting.is_empty() {
            let rows = sqlx::query(
                "SELECT seq, event_json,
                        json_extract(event_json, '$.request.request_id') AS request_id
                   FROM daemon_wire_events INDEXED BY idx_daemon_wire_events_thread_seq
                  WHERE thread_id = ?1 AND seq < ?2
                    AND json_extract(event_json, '$.type') = 'guest_requested'
                    AND json_extract(event_json, '$.request.request_id')
                        IN (SELECT value FROM json_each(?3))
                  ORDER BY seq DESC
                  LIMIT ?4",
            )
            .bind(thread_id.as_str())
            .bind(from)
            .bind(serde_json::to_string(&waiting)?)
            .bind(i64::try_from(waiting.len()).unwrap_or(i64::MAX))
            .fetch_all(&self.reader)
            .await?;
            if rows.is_empty() {
                break;
            }
            for row in rows {
                from = row.try_get("seq")?;
                let request_id: String = row.try_get("request_id")?;
                let seq = u64::try_from(from).unwrap_or(0);
                if !waiting.remove(request_id.as_str())
                    || seq >= below
                    || self.guest_resolution_exists(thread_id, &request_id).await?
                {
                    continue;
                }
                events.push(WireEvent {
                    seq,
                    thread_id: thread_id.clone(),
                    event: super::owned_event(row.try_get("event_json")?, thread_id)?,
                });
            }
        }
        events.reverse();
        Ok(events)
    }

    /// [`Journal::read_wire_of_types`]: SQLite reads every row's type, and
    /// only the rows asked for are decoded.
    pub(super) async fn wire_rows_of_types(
        &self,
        thread_id: &ThreadId,
        types: &[&str],
    ) -> Result<Vec<WireEvent>, JournalError> {
        let rows: Vec<(i64, String)> = sqlx::query_as(
            "SELECT seq, event_json
               FROM daemon_wire_events INDEXED BY idx_daemon_wire_events_thread_seq
              WHERE thread_id = ?1
                AND json_extract(event_json, '$.type') IN (SELECT value FROM json_each(?2))
              ORDER BY seq ASC",
        )
        .bind(thread_id.as_str())
        .bind(serde_json::to_string(types)?)
        .fetch_all(&self.reader)
        .await?;
        let mut events = Vec::with_capacity(rows.len());
        for (seq, json) in rows {
            events.push(WireEvent {
                seq: u64::try_from(seq).unwrap_or(0),
                thread_id: thread_id.clone(),
                event: super::owned_event(&json, thread_id)?,
            });
        }
        Ok(events)
    }

    /// [`Journal::newest_turn_started`], found from the thread's end.
    pub(super) async fn last_turn_started(
        &self,
        thread_id: &ThreadId,
    ) -> Result<Option<(u64, TurnId)>, JournalError> {
        let row: Option<(i64, Option<String>)> = sqlx::query_as(
            "SELECT seq, json_extract(event_json, '$.turn_id')
               FROM daemon_wire_events INDEXED BY idx_daemon_wire_events_thread_seq
              WHERE thread_id = ?
                AND json_extract(event_json, '$.type') = 'turn_started'
                AND json_extract(event_json, '$.thread_id') = thread_id
              ORDER BY seq DESC
              LIMIT 1",
        )
        .bind(thread_id.as_str())
        .fetch_optional(&self.reader)
        .await?;
        Ok(row.and_then(|(seq, turn_id)| Some((u64::try_from(seq).ok()?, TurnId::new(turn_id?)))))
    }

    /// [`Journal::ensure_rewind_index`]: built in the background, since on an
    /// older daemon's large journal the build parses every row.
    pub(super) async fn build_rewind_index(&self) -> Result<(), JournalError> {
        if self.rewind_index.load(Ordering::Acquire) {
            return Ok(());
        }
        sqlx::query(
            "CREATE INDEX IF NOT EXISTS idx_daemon_wire_events_rewinds
             ON daemon_wire_events (thread_id, seq)
             WHERE json_extract(event_json, '$.type') = 'thread_rewound'",
        )
        .execute(&self.pool)
        .await?;
        self.rewind_index.store(true, Ordering::Release);
        Ok(())
    }

    /// [`Journal::removed_turns`]: one lookup for a thread that was never
    /// rewound, once the index is there; a walk of the thread until then.
    pub(super) async fn turns_rewound_away(
        &self,
        thread_id: &ThreadId,
    ) -> Result<HashSet<TurnId>, JournalError> {
        let index = if self.rewind_index.load(Ordering::Acquire) {
            "idx_daemon_wire_events_rewinds"
        } else {
            "idx_daemon_wire_events_thread_seq"
        };
        let rewound: Option<i64> = sqlx::query_scalar(&format!(
            "SELECT seq FROM daemon_wire_events INDEXED BY {index}
              WHERE thread_id = ?
                AND json_extract(event_json, '$.type') = 'thread_rewound'
              LIMIT 1"
        ))
        .bind(thread_id.as_str())
        .fetch_optional(&self.reader)
        .await?;
        if rewound.is_none() {
            return Ok(HashSet::new());
        }
        let events = self
            .wire_rows_of_types(
                thread_id,
                &["turn_started", "item_completed", "thread_rewound"],
            )
            .await?;
        Ok(rewound_turns(events.iter().map(|wire| &wire.event)))
    }

    /// How much of the journal's file holds nothing, and where the file is;
    /// `None` for an in-memory journal.
    pub(super) async fn file_space(
        &self,
    ) -> Result<Option<(std::path::PathBuf, StoreSpace)>, JournalError> {
        let options = self.pool.connect_options();
        let path = options.get_filename();
        if !path.is_file() {
            return Ok(None);
        }
        Ok(Some((path.to_path_buf(), self.store.space().await?)))
    }

    /// Rebuilds the file without its free pages ([`Journal::reclaim_space`]).
    pub(super) async fn rebuild_file(&self) -> Result<(), JournalError> {
        Ok(self.store.reclaim().await?)
    }

    /// Gives one batch of free pages back to the disk
    /// ([`Journal::release_free_space`]).
    pub(super) async fn release_pages(&self) -> Result<bool, JournalError> {
        let released = self
            .store
            .release_free_pages(RELEASED_PAGES, KEPT_FREE_PAGES)
            .await?;
        Ok(released >= RELEASED_PAGES)
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::sync::atomic::AtomicUsize;

    use rein_core::apply_all;
    use rein_protocol::{
        AgentState, ApprovalKind, HarnessKind, HostId, McpAppRef, ToolCall, ToolCallStatus,
        ToolStats, TurnStatus,
    };

    use super::*;
    use crate::journal::{JournaledItem, JournaledTurn, ThreadMeta};

    fn meta(thread: &str) -> ThreadMeta {
        ThreadMeta::for_tests(
            ThreadId::new(thread),
            HostId::new("host_upkeep"),
            HarnessKind::ClaudeCode,
            Utc::now(),
        )
    }

    /// Each rewind cuts at its message's turn, also after an earlier cut, and
    /// a late event of a removed turn neither brings it back nor names a cut.
    #[test]
    fn rewinds_cut_at_their_message_and_late_events_stay_removed() {
        let prompt = |turn: &str, id: &str| Event::ItemCompleted {
            thread_id: ThreadId::new("th_cut"),
            turn_id: TurnId::new(turn),
            item: Item::Message {
                item_id: id.into(),
                role: MessageRole::User,
                text: "words".into(),
                attachments: Vec::new(),
            },
            at: None,
        };
        let rewind = |id: &str| Event::ThreadRewound {
            thread_id: ThreadId::new("th_cut"),
            before_item_id: id.into(),
            files_restored: false,
            restore_id: None,
            at: Utc::now(),
        };
        let removed = |events: &[Event]| {
            let mut turns: Vec<String> = rewound_turns(events)
                .iter()
                .map(|turn| turn.as_str().to_owned())
                .collect();
            turns.sort();
            turns
        };
        let mut events = vec![
            prompt("t1", "p1"),
            prompt("t2", "p2"),
            prompt("t3", "p3"),
            // A steer of an older turn does not move it.
            prompt("t2", "s2"),
            prompt("t4", "p4"),
            rewind("p3"),
        ];
        assert_eq!(removed(&events), ["t3", "t4"]);

        events.extend([
            prompt("t4", "late"),
            prompt("t5", "p5"),
            prompt("t6", "p6"),
            // Messages of removed turns, and one never seen, cut nothing.
            rewind("p4"),
            rewind("late"),
            rewind("unknown"),
        ]);
        assert_eq!(removed(&events), ["t3", "t4"]);

        events.push(rewind("p6"));
        assert_eq!(removed(&events), ["t3", "t4", "t6"]);

        // A steer names its own turn, wherever it was written.
        events.push(rewind("s2"));
        assert_eq!(removed(&events), ["t2", "t3", "t4", "t5", "t6"]);
    }

    /// The lifecycle events of one turn with `tools` tool calls.
    fn working_turn(tools: usize) -> Vec<ThreadEvent> {
        let at = Utc::now();
        let mut events = vec![
            ThreadEvent::TurnQueued { at },
            ThreadEvent::TurnStarted { at },
        ];
        for _ in 0..tools {
            for state in [AgentState::RunningTool, AgentState::Thinking] {
                events.push(ThreadEvent::AgentStateChanged {
                    state,
                    at: Utc::now(),
                });
            }
        }
        events.push(ThreadEvent::TurnCompleted {
            status: TurnStatus::Completed,
            at: Utc::now(),
        });
        events
    }

    async fn replayed(journal: &SqliteJournal, meta: &ThreadMeta) -> ThreadState {
        let log = journal.read_domain(&meta.thread_id).await.unwrap();
        apply_all(ThreadState::new(meta.created_at), &log)
    }

    /// The state a start restores, and how many lifecycle rows it read.
    async fn restored(journal: &SqliteJournal, meta: &ThreadMeta) -> (ThreadState, usize) {
        let before = journal.lifecycle_rows_read.load(Ordering::SeqCst);
        let state = journal
            .read_lifecycle(&meta.thread_id, meta.created_at)
            .await
            .unwrap();
        let after = journal.lifecycle_rows_read.load(Ordering::SeqCst);
        (state, after - before)
    }

    async fn stored_states(journal: &SqliteJournal) -> i64 {
        sqlx::query_scalar("SELECT COUNT(*) FROM daemon_lifecycle_states")
            .fetch_one(&journal.pool)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn batched_recovery_matches_replay_and_leaves_misfits_for_repair() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        for n in 0..70 {
            let thread = meta(&format!("th_{n}"));
            if n < 2 {
                journal
                    .append(&thread, &working_turn(150), &[])
                    .await
                    .unwrap();
                journal
                    .store_lifecycle_state(&thread.thread_id)
                    .await
                    .unwrap();
            }
            journal
                .append(&thread, &working_turn(n), &[])
                .await
                .unwrap();
        }
        sqlx::query("UPDATE daemon_lifecycle_states SET mark = 'broken' WHERE thread_id = 'th_1'")
            .execute(&journal.pool)
            .await
            .unwrap();
        let metas = journal.list_threads().await.unwrap();
        let states = restore_states(&journal.reader, &metas, None).await.unwrap();
        assert_eq!(states.len(), 69);
        for meta in metas {
            if meta.thread_id.as_str() == "th_1" {
                assert!(!states.contains_key(&meta.thread_id));
            } else {
                assert_eq!(states[&meta.thread_id], replayed(&journal, &meta).await);
            }
        }
        sqlx::query("DROP TABLE daemon_lifecycle_states")
            .execute(&journal.pool)
            .await
            .unwrap();
        assert!(matches!(
            journal
                .read_lifecycle(&ThreadId::new("th_1"), Utc::now())
                .await,
            Err(JournalError::Database(_))
        ));
    }

    #[tokio::test]
    async fn a_start_replays_only_what_came_after_the_stored_state() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let (busy, quiet) = (meta("th_busy"), meta("th_quiet"));
        journal.append(&quiet, &working_turn(3), &[]).await.unwrap();
        for _ in 0..4 {
            journal
                .append(&busy, &working_turn(500), &[])
                .await
                .unwrap();
        }
        let whole = replayed(&journal, &busy).await;
        assert_eq!(restored(&journal, &busy).await, (whole.clone(), 4 * 1003));

        // Only the long log is worth a stored state.
        assert_eq!(
            journal.lifecycle_states_due().await.unwrap(),
            std::slice::from_ref(&busy.thread_id)
        );
        journal
            .store_lifecycle_state(&busy.thread_id)
            .await
            .unwrap();
        assert!(journal.lifecycle_states_due().await.unwrap().is_empty());
        assert_eq!(restored(&journal, &busy).await, (whole, 1));
        assert_eq!(
            journal.read_domain(&busy.thread_id).await.unwrap().len(),
            4 * 1003,
            "the log keeps every event"
        );

        // What came after is folded on top, and the next pass goes on from
        // the state stored last.
        journal
            .append(&busy, &working_turn(200), &[])
            .await
            .unwrap();
        let whole = replayed(&journal, &busy).await;
        assert_eq!(restored(&journal, &busy).await, (whole.clone(), 404));
        assert_eq!(journal.lifecycle_states_due().await.unwrap().len(), 1);
        journal
            .store_lifecycle_state(&busy.thread_id)
            .await
            .unwrap();
        assert_eq!(restored(&journal, &busy).await, (whole, 1));
    }

    /// Whatever is wrong with a stored state, the start is the full replay's,
    /// and the bad row is gone so the next pass writes a good one.
    #[tokio::test]
    async fn a_stored_state_that_does_not_fit_falls_back_to_the_full_replay() {
        let spoil = [
            // Unreadable, and readable but not what was stored.
            "UPDATE daemon_lifecycle_states SET state_json = '{\"phase\":'",
            "UPDATE daemon_lifecycle_states
                SET state_json = json_set(state_json, '$.turn_count', 99)",
            // Folded by another version of the rules.
            "UPDATE daemon_lifecycle_states SET mark = '00ff'",
            // Ahead of the log, or tied to another event than it ends at.
            "UPDATE daemon_lifecycle_states SET through_seq = through_seq + 5000",
            "UPDATE daemon_lifecycle_states SET through_seq = through_seq - 1",
            // The log under it is not the one it was folded from.
            "UPDATE thread_events
                SET event_json = replace(event_json, '\"completed\"', '\"failed\"')
              WHERE seq = (SELECT MAX(seq) FROM thread_events)",
            // Another thread's creation time is another first state.
            "UPDATE daemon_threads SET created_at = '2020-01-01T00:00:00+00:00'",
        ];
        for sql in spoil {
            let journal = SqliteJournal::in_memory().await.unwrap();
            let mut thread = meta("th_spoiled");
            journal
                .append(&thread, &working_turn(300), &[])
                .await
                .unwrap();
            journal
                .store_lifecycle_state(&thread.thread_id)
                .await
                .unwrap();
            assert_eq!(restored(&journal, &thread).await.1, 1);
            sqlx::query(sql).execute(&journal.pool).await.unwrap();
            thread.created_at = journal.list_threads().await.unwrap()[0].created_at;

            let whole = replayed(&journal, &thread).await;
            assert_eq!(restored(&journal, &thread).await.0, whole, "{sql}");
            assert_eq!(stored_states(&journal).await, 0, "{sql}");
            journal
                .store_lifecycle_state(&thread.thread_id)
                .await
                .unwrap();
            assert_eq!(restored(&journal, &thread).await, (whole, 1), "{sql}");
        }
    }

    #[tokio::test]
    async fn the_lifecycle_log_has_one_index() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let indexes: Vec<String> = sqlx::query_scalar(
            "SELECT name FROM sqlite_master WHERE type = 'index' AND tbl_name = 'thread_events'",
        )
        .fetch_all(&journal.pool)
        .await
        .unwrap();
        assert_eq!(indexes, ["sqlite_autoindex_thread_events_1"]);
        for sql in [
            "SELECT seq, event_json FROM thread_events
              WHERE thread_id = 'a' AND seq > 3 ORDER BY seq ASC",
            "SELECT COALESCE(MAX(seq), 0) FROM thread_events WHERE thread_id = 'a'",
        ] {
            let plan: Vec<String> = sqlx::query(&format!("EXPLAIN QUERY PLAN {sql}"))
                .fetch_all(&journal.pool)
                .await
                .unwrap()
                .iter()
                .map(|row| row.try_get("detail").unwrap())
                .collect();
            assert!(
                plan.iter()
                    .any(|step| step.contains("sqlite_autoindex_thread_events_1"))
                    && !plan.iter().any(|step| step.contains("TEMP B-TREE")),
                "{plan:?}"
            );
        }
    }

    fn call(id: &str, status: ToolCallStatus) -> ToolCall {
        let at = Utc::now();
        ToolCall {
            tool_call_id: id.into(),
            name: "Write".into(),
            status,
            summary: "a.rs".into(),
            input: None,
            is_command: None,
            output: None,
            started_at: at,
            completed_at: (status != ToolCallStatus::Running).then_some(at),
            stats: None,
            mcp_app: None,
        }
    }

    fn shown(thread: &str, turn: &str, tool_call: ToolCall) -> Event {
        Event::ToolCall {
            thread_id: ThreadId::new(thread),
            turn_id: TurnId::new(turn),
            tool_call,
        }
    }

    /// A call as Claude Code writes it: announced, running with its input,
    /// finished with input and output.
    fn written_call(thread: &str, turn: &str, id: &str) -> Vec<Event> {
        let input = Some(serde_json::json!({ "content": "x".repeat(200) }));
        vec![
            shown(thread, turn, call(id, ToolCallStatus::Running)),
            shown(
                thread,
                turn,
                ToolCall {
                    input: input.clone(),
                    ..call(id, ToolCallStatus::Running)
                },
            ),
            shown(
                thread,
                turn,
                ToolCall {
                    input,
                    output: Some("ok".into()),
                    ..call(id, ToolCallStatus::Completed)
                },
            ),
        ]
    }

    /// The transcript as every reader ends up with it: one card per call and
    /// turn at its first row's place, the newest row on it, and an earlier
    /// row's stats when the newest has none (`upsertTool` in projection.ts).
    fn folded(turns: &[JournaledTurn]) -> Vec<(TurnId, Vec<JournaledItem>)> {
        turns
            .iter()
            .map(|turn| {
                let mut items: Vec<JournaledItem> = Vec::new();
                for item in &turn.items {
                    let JournaledItem::ToolCall { tool_call } = item else {
                        items.push(item.clone());
                        continue;
                    };
                    let earlier = items.iter_mut().find_map(|item| match item {
                        JournaledItem::ToolCall { tool_call: shown }
                            if shown.tool_call_id == tool_call.tool_call_id =>
                        {
                            Some(shown)
                        }
                        _ => None,
                    });
                    match earlier {
                        Some(shown) => {
                            let stats = tool_call.stats.or(shown.stats);
                            *shown = ToolCall {
                                stats,
                                ..tool_call.clone()
                            };
                        }
                        None => items.push(item.clone()),
                    }
                }
                (turn.turn_id.clone(), items)
            })
            .collect()
    }

    async fn rows(journal: &SqliteJournal, thread: &str) -> usize {
        journal
            .read_wire_since(&ThreadId::new(thread), 0)
            .await
            .unwrap()
            .len()
    }

    #[tokio::test]
    async fn a_damaged_final_card_preserves_earlier_tool_input() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        journal
            .append(
                &meta("working"),
                &[],
                &written_call("working", "turn", "call"),
            )
            .await
            .unwrap();
        sqlx::query("UPDATE daemon_wire_events SET event_json=json_remove(event_json,'$.tool_call.name') WHERE seq=3").execute(&journal.pool).await.unwrap();
        assert_eq!(journal.compact_tool_calls(3).await.unwrap().removed, 0);
    }

    #[tokio::test]
    async fn held_calls_keep_intermediate_rows() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        for name in ["held", "working"] {
            journal
                .append(&meta(name), &[], &written_call(name, "turn", "call"))
                .await
                .unwrap();
        }
        journal.set_compaction_holds(HashSet::from([ThreadId::new("held")]));
        journal
            .compact_tool_calls(journal.head().await.unwrap())
            .await
            .unwrap();
        assert_eq!(rows(&journal, "held").await, 3);
        assert_eq!(rows(&journal, "working").await, 2);
    }

    #[tokio::test]
    async fn a_finished_call_keeps_its_first_and_last_row() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let meta = meta("th_calls");
        let say = |turn: &str, id: &str| Event::ItemCompleted {
            thread_id: ThreadId::new("th_calls"),
            turn_id: TurnId::new(turn),
            item: Item::Message {
                item_id: id.into(),
                role: MessageRole::Assistant,
                text: "words".into(),
                attachments: Vec::new(),
            },
            at: None,
        };
        // Two turns that use one call id, a call that never finished, one
        // that finished twice, and another thread with the same ids.
        let mut events = written_call("th_calls", "t1", "c1");
        events.insert(1, say("t1", "between"));
        events.extend(written_call("th_calls", "t2", "c1"));
        events.extend([
            shown("th_calls", "t2", call("c2", ToolCallStatus::Running)),
            shown("th_calls", "t2", call("c2", ToolCallStatus::Running)),
            shown("th_calls", "t2", call("c2", ToolCallStatus::Running)),
        ]);
        events.extend(written_call("th_calls", "t2", "c3"));
        events.extend([
            say("t2", "after"),
            shown(
                "th_calls",
                "t2",
                ToolCall {
                    input: Some(serde_json::json!({ "content": "x" })),
                    output: Some("late".into()),
                    ..call("c3", ToolCallStatus::Failed)
                },
            ),
        ]);
        journal.append(&meta, &[], &events).await.unwrap();
        let thread = ThreadId::new("th_calls");
        let horizon = journal.head().await.unwrap();
        // Above the horizon nothing goes yet.
        journal
            .append(&meta, &[], &written_call("th_calls", "t3", "c1"))
            .await
            .unwrap();
        let head = journal.head().await.unwrap();
        let before = folded(&journal.read_journaled_turns(&thread).await.unwrap());
        let count = rows(&journal, "th_calls").await;

        let done = journal.compact_tool_calls(horizon).await.unwrap();
        assert_eq!(
            done,
            ToolCallCompaction {
                removed: 3,
                more: false
            }
        );
        assert_eq!(rows(&journal, "th_calls").await, count - 3);
        assert_eq!(journal.write_counts().pruned_wire_events, 3);
        assert_eq!(
            folded(&journal.read_journaled_turns(&thread).await.unwrap()),
            before
        );
        assert_eq!(journal.head().await.unwrap(), head, "the head never moves");
        // The cursor remembers the walk, and goes on from there.
        assert_eq!(
            journal.compact_tool_calls(horizon).await.unwrap(),
            ToolCallCompaction::default()
        );
        assert_eq!(journal.compact_tool_calls(head).await.unwrap().removed, 1);
        assert_eq!(
            folded(&journal.read_journaled_turns(&thread).await.unwrap()),
            before
        );
    }

    /// A row that holds what the finished one lacks stays: the diffstat an ACP
    /// agent sends once, an MCP App, an input the end leaves out.
    #[tokio::test]
    async fn a_row_with_something_of_its_own_is_kept() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let app = McpAppRef {
            server: "charts".into(),
            server_id: None,
            tool: "draw".into(),
            resource_uri: "ui://chart".into(),
            arguments: serde_json::json!({}),
            result: serde_json::json!({}),
        };
        let own = [
            ToolCall {
                stats: Some(ToolStats::Diff {
                    added: 3,
                    removed: 1,
                }),
                ..call("c1", ToolCallStatus::Running)
            },
            ToolCall {
                mcp_app: Some(Box::new(app.clone())),
                ..call("c1", ToolCallStatus::Running)
            },
            ToolCall {
                input: Some(serde_json::json!({ "path": "a.rs" })),
                ..call("c1", ToolCallStatus::Running)
            },
        ];
        let mut events = vec![shown("th_own", "t1", call("c1", ToolCallStatus::Running))];
        events.extend(own.map(|call| shown("th_own", "t1", call)));
        events.push(shown("th_own", "t1", call("c1", ToolCallStatus::Running)));
        events.push(shown("th_own", "t1", call("c1", ToolCallStatus::Completed)));
        journal.append(&meta("th_own"), &[], &events).await.unwrap();
        let thread = ThreadId::new("th_own");
        let before = folded(&journal.read_journaled_turns(&thread).await.unwrap());
        let head = journal.head().await.unwrap();
        assert_eq!(journal.compact_tool_calls(head).await.unwrap().removed, 1);
        assert_eq!(rows(&journal, "th_own").await, 5);
        assert_eq!(
            folded(&journal.read_journaled_turns(&thread).await.unwrap()),
            before
        );
        assert_eq!(
            journal.find_mcp_app(&thread, "c1").await.unwrap(),
            Some(app)
        );
    }

    /// A batch that fails half way (as a crash or a full disk would end it)
    /// changes nothing, and the next one does all of its work.
    #[tokio::test]
    async fn a_failed_batch_removes_nothing_and_is_done_again() {
        let journal = SqliteJournal::in_memory().await.unwrap();
        let mut events = written_call("th_fail", "t1", "c1");
        events.extend(written_call("th_fail", "t1", "c2"));
        let seqs = journal
            .append(&meta("th_fail"), &[], &events)
            .await
            .unwrap();
        let before = journal.read_wire_since_global(0).await.unwrap();
        let head = journal.head().await.unwrap();
        // The second call's row refuses to go, after the first call's went.
        sqlx::query(&format!(
            "CREATE TRIGGER fail_prune BEFORE DELETE ON daemon_wire_events
             WHEN OLD.seq = {} BEGIN SELECT RAISE(ABORT, 'no'); END",
            seqs[4]
        ))
        .execute(&journal.pool)
        .await
        .unwrap();
        assert!(journal.compact_tool_calls(head).await.is_err());
        assert_eq!(journal.read_wire_since_global(0).await.unwrap(), before);
        assert_eq!(journal.write_counts().pruned_wire_events, 0);

        sqlx::query("DROP TRIGGER fail_prune")
            .execute(&journal.pool)
            .await
            .unwrap();
        assert_eq!(journal.compact_tool_calls(head).await.unwrap().removed, 2);
    }

    /// Runs `read` and counts the SQLite VM steps it took, on the in-memory
    /// journal's one connection.
    async fn steps<T>(journal: &SqliteJournal, read: impl Future<Output = T>) -> (T, usize) {
        let count = Arc::new(AtomicUsize::new(0));
        {
            let counter = Arc::clone(&count);
            let mut connection = journal.pool.acquire().await.unwrap();
            let mut handle = connection.lock_handle().await.unwrap();
            handle.set_progress_handler(1, move || {
                counter.fetch_add(1, Ordering::Relaxed);
                true
            });
        }
        let answer = read.await;
        {
            let mut connection = journal.pool.acquire().await.unwrap();
            let mut handle = connection.lock_handle().await.unwrap();
            handle.remove_progress_handler();
        }
        (answer, count.load(Ordering::Relaxed))
    }

    /// ADR-263: a card at the end of a long thread is found from there. The
    /// cost is the same whatever lies before it.
    #[tokio::test]
    async fn an_open_card_costs_the_same_in_a_long_thread() {
        let thread = ThreadId::new("th_long");
        let asked = |id: &str| Event::ApprovalRequested {
            thread_id: ThreadId::new("th_long"),
            turn_id: TurnId::new("t1"),
            approval_id: id.into(),
            subagent_id: None,
            native_subagent: None,
            questions: Vec::new(),
            kind: ApprovalKind::Command,
            prompt: "allow?".into(),
            options: Vec::new(),
        };
        let guest = Event::GuestRequested {
            thread_id: thread.clone(),
            request: rein_protocol::GuestRequest {
                request_id: "g1".into(),
                thread_id: thread.clone(),
                text: "hello".into(),
                attachments: Vec::new(),
                created_at: Utc::now(),
            },
        };
        let mut costs = Vec::new();
        for length in [50, 5_000] {
            let journal = SqliteJournal::in_memory().await.unwrap();
            let filler: Vec<Event> = (0..length)
                .map(|index| Event::MessageDelta {
                    thread_id: thread.clone(),
                    turn_id: TurnId::new("t1"),
                    item_id: "m1".into(),
                    text: format!("word {index}"),
                })
                .collect();
            let oldest = journal
                .append(&meta("th_long"), &[], &[asked("a_old")])
                .await
                .unwrap();
            journal
                .append(&meta("th_long"), &[], &filler)
                .await
                .unwrap();
            let seqs = journal
                .append(
                    &meta("th_long"),
                    &[],
                    &[guest.clone(), asked("a1"), asked("a2")],
                )
                .await
                .unwrap();
            let ids = |ids: &[&str]| ids.iter().map(|id| id.to_string()).collect::<Vec<_>>();
            let open = ids(&["a1", "a2"]);
            let (found, cards) =
                steps(&journal, journal.first_open_wait(&thread, &open, &[])).await;
            assert_eq!(found.unwrap(), Some(seqs[1]));
            let waiting = ids(&["g1"]);
            let (found, guests) = steps(
                &journal,
                journal.unresolved_guest_requests(&thread, seqs[2], &waiting),
            )
            .await;
            assert_eq!(found.unwrap().len(), 1);
            costs.push((cards, guests));

            // One asked at the very start is still found.
            let open = ids(&["a2", "a_old"]);
            let found = journal.first_open_wait(&thread, &open, &[]).await.unwrap();
            assert_eq!(found, Some(oldest[0]));
        }
        assert!(costs[0].0 > 0 && costs[0].1 > 0, "{costs:?}");
        assert!(costs[1].0 <= costs[0].0 * 2, "{costs:?}");
        assert!(costs[1].1 <= costs[0].1 * 2, "{costs:?}");
    }

    /// Giving space back changes the file's size and nothing else.
    #[tokio::test]
    async fn reclaiming_space_keeps_the_journal_as_it_was() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("events.db");
        let journal = SqliteJournal::connect(&path).await.unwrap();
        let thread = ThreadId::new("th_space");
        let row = |text: String| Event::MessageDelta {
            thread_id: ThreadId::new("th_space"),
            turn_id: TurnId::new("t1"),
            item_id: "m1".into(),
            text,
        };
        journal
            .append(&meta("th_space"), &working_turn(2), &[row("kept".into())])
            .await
            .unwrap();
        let filler: Vec<Event> = (0..3_000).map(|_| row("x".repeat(500))).collect();
        journal
            .append(&meta("th_space"), &[], &filler)
            .await
            .unwrap();
        let head = journal.head().await.unwrap();
        sqlx::query("DELETE FROM daemon_wire_events WHERE seq > 1")
            .execute(&journal.pool)
            .await
            .unwrap();
        let id = journal.journal_id().await.unwrap();
        let (file, before) = journal.space().await.unwrap().unwrap();
        assert_eq!(file, path);
        assert!(before.free_bytes > 1_000_000, "{before:?}");

        journal.reclaim_space().await.unwrap();

        let (_, after) = journal.space().await.unwrap().unwrap();
        assert_eq!(after.free_bytes, 0);
        assert!(after.file_bytes < before.file_bytes / 2, "{after:?}");
        assert_eq!(journal.journal_id().await.unwrap(), id);
        assert_eq!(journal.read_wire_since(&thread, 0).await.unwrap().len(), 1);
        assert_eq!(journal.read_domain(&thread).await.unwrap().len(), 7);
        let next = journal
            .append(&meta("th_space"), &[], &[row("next".into())])
            .await
            .unwrap();
        assert_eq!(next, [head + 1], "a removed sequence is never used again");
        assert!(!journal.release_free_space().await.unwrap());
        assert!(
            SqliteJournal::in_memory()
                .await
                .unwrap()
                .space()
                .await
                .unwrap()
                .is_none()
        );
    }
}
