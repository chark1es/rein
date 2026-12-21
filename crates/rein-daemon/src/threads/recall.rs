//! The manager's side of in-thread recall (ADR-246): it runs the index
//! ([`crate::thread_recall`]) with the Labs switch, queues a thread whenever
//! one of its turns completes, and answers `rein__thread_search` and
//! `rein__thread_read {entries}` for the calling thread.
//!
//! Both answer in `thread_read`'s numbering: the thread's readable history
//! as the handoff and the checkpoint number it, so a checkpoint's `[#N]` is
//! an entry here. The search covers the thread and the threads it was forked
//! from (a fork's copy keeps its source's turn and item ids), and every hit
//! is placed in the calling thread's history; a hit the history does not
//! hold (past a rewind, after the fork point, a message no provider has
//! accepted) is dropped.

use std::collections::{HashMap, HashSet};

use rein_protocol::ToolCall;

use super::*;
use crate::compaction::mask::mask_all;
use crate::thread_recall::{
    self, MAX_ENTRIES, Query, RawHit, RecallEntries, RecallEntry, RecallHit, RecallKind,
    SEARCH_CATCH_UP_BATCHES, ThreadRecall,
};

/// How far up its fork sources a thread's search reaches.
const LINEAGE_DEPTH: usize = 8;

/// Extra candidates a search asks the index for, beyond the limit, since
/// some fall outside the calling thread's history.
const CANDIDATE_FACTOR: usize = 4;

/// The most candidates a search asks for per thread and pass, however many
/// fall outside the history: it pages up to this before giving up.
const MAX_CANDIDATES: usize = 2_000;

impl Inner {
    /// The recall index while it is on.
    fn recall_on(&self) -> Option<&Arc<ThreadRecall>> {
        self.recall.get().filter(|recall| recall.is_on())
    }

    /// Called after every committed append: a completed turn queues its
    /// thread for indexing. Never waits and never fails the append.
    pub(super) fn recall_after_commit(&self, thread_id: &ThreadId, wire: &[Event]) {
        if !wire
            .iter()
            .any(|event| matches!(event, Event::TurnCompleted { .. }))
        {
            return;
        }
        if let Some(recall) = self.recall_on() {
            recall.queue(thread_id);
        }
    }
}

impl ThreadManager {
    /// Opens the recall index over the journal's database and applies the
    /// switch as it stands at start: on makes the tables and backfills, off
    /// drops them (ADR-246). A journal without a database has no recall.
    pub(super) fn install_recall(&self, enabled: bool) {
        let Some(pool) = self.inner.journal.sql_pool() else {
            return;
        };
        let recall = ThreadRecall::new(pool.clone());
        // The daemon installs its redactor after this; the index reads it
        // each time and indexes nothing until it is there.
        let inner = Arc::downgrade(&self.inner);
        recall.set_redactor_source(Arc::new(move || {
            inner
                .upgrade()
                .and_then(|inner| inner.redactor.get().cloned())
        }));
        if self.inner.recall.set(Arc::clone(&recall)).is_err() {
            return;
        }
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        // Taken now, with the switch as read: a switch-off before the task
        // runs wins.
        let switch = enabled.then(|| recall.want_on());
        runtime.spawn(async move {
            recall.start(switch).await;
        });
    }

    /// The Labs switch changed: on makes the tables if needed and starts the
    /// backfill; off stops indexing now (the tables go at the next start).
    /// The change is recorded before this returns, so an on whose table
    /// setup is still running when the switch goes off again stays off.
    pub(super) fn recall_switched(&self, enabled: bool) {
        let Some(recall) = self.inner.recall.get() else {
            return;
        };
        if !enabled {
            recall.disable();
            return;
        }
        let switch = recall.want_on();
        let recall = Arc::clone(recall);
        let Ok(runtime) = tokio::runtime::Handle::try_current() else {
            return;
        };
        runtime.spawn(async move {
            if let Err(error) = recall.enable_for(switch).await {
                tracing::warn!(%error, "could not turn the thread recall index on");
            }
        });
    }

    /// The thread and the threads it was forked from, nearest first. A
    /// source that is gone ends the lineage.
    async fn recall_lineage(&self, thread_id: &ThreadId) -> Result<Vec<ThreadId>, ManagerError> {
        let mut lineage: Vec<ThreadId> = Vec::new();
        let mut current = Some(thread_id.clone());
        while let Some(thread) = current.take() {
            let handle = match self.inner.handle(&thread).await {
                Ok(handle) => handle,
                Err(_) if !lineage.is_empty() => break,
                Err(error) => return Err(error),
            };
            let parent = {
                let record = handle.lock().await;
                record
                    .meta
                    .forked_from
                    .as_ref()
                    .map(|forked| forked.thread_id.clone())
            };
            lineage.push(thread);
            if lineage.len() < LINEAGE_DEPTH {
                current = parent.filter(|parent| !lineage.contains(parent));
            }
        }
        Ok(lineage)
    }

    /// `rein__thread_search` (ADR-246, DESIGN §5.4): the entries of
    /// `thread_id`'s readable history that best match `query`, ranked by
    /// BM25 with entries matching every term first, at most `limit`.
    pub async fn thread_search(
        &self,
        thread_id: &ThreadId,
        query: &str,
        kind: Option<RecallKind>,
        limit: usize,
    ) -> Result<Vec<RecallHit>, ManagerError> {
        let recall = self.inner.recall_on().cloned().ok_or_else(|| {
            ManagerError::Conflict(
                "thread search is off on this computer (Settings → Labs → Compaction checkpoints)"
                    .into(),
            )
        })?;
        let lineage = self.recall_lineage(thread_id).await?;
        let Some(query) = Query::parse(query) else {
            return Ok(Vec::new());
        };
        let limit = limit.clamp(1, thread_recall::MAX_LIMIT);
        // A thread that is behind (a fork's copy, a turn still queued for
        // the worker) is brought up to date first, within a bound.
        for thread in &lineage {
            if let Err(error) = recall.catch_up(thread, SEARCH_CATCH_UP_BATCHES).await {
                tracing::warn!(%error, thread = %thread, "could not index a thread before a search");
            }
        }
        let history = self.inner.journaled_history(thread_id).await?;
        let positions: HashMap<(&str, &str), u32> = history
            .iter()
            .enumerate()
            .map(|(index, entry)| {
                (
                    (entry.turn_id.as_str(), entry.item_id.as_str()),
                    u32::try_from(index + 1).unwrap_or(u32::MAX),
                )
            })
            .collect();
        // The index ranks entries a rewind removed (or past a fork point)
        // with the rest: candidates are asked for in growing pages until
        // enough land in the history or the matches run out.
        let mut candidates = limit * CANDIDATE_FACTOR + 10;
        let placed = loop {
            let (raw, capped) = recall
                .search_page(&lineage, &query, kind, candidates)
                .await
                .map_err(|error| {
                    ManagerError::Internal(format!("thread search failed: {error}"))
                })?;
            let placed = place(raw, &positions, limit);
            if placed.len() >= limit || !capped || candidates >= MAX_CANDIDATES {
                break placed;
            }
            candidates = (candidates * 4).min(MAX_CANDIDATES);
        };
        let mut hits = Vec::with_capacity(placed.len());
        for (entry, hit) in placed {
            let text = match recall.entry_at(hit.seq).await {
                Ok(Some(found)) => found.text,
                Ok(None) => String::new(),
                Err(error) => {
                    tracing::warn!(%error, "could not read a recall hit's journal row");
                    String::new()
                }
            };
            let matched = query.matched(&text);
            hits.push(RecallHit {
                entry,
                role: hit.role.as_str(),
                kind: hit.kind.as_str(),
                snippet: thread_recall::snippet(&text, &thread_recall::needles(&query, &matched)),
                why: thread_recall::why(&query, &text),
            });
        }
        Ok(hits)
    }

    /// `rein__thread_read {entries}` (ADR-246): exactly the named entries of
    /// `thread_id`'s readable history, at most [`MAX_ENTRIES`]. A message is
    /// its text; a tool call is its name, status, summary, path and the tail
    /// of its output (what the search indexed), fuller than the one-line
    /// activity a page shows. Entries the history does not have are listed
    /// as missing.
    pub async fn thread_entries(
        &self,
        thread_id: &ThreadId,
        wanted: &[u32],
    ) -> Result<RecallEntries, ManagerError> {
        self.inner.handle(thread_id).await?;
        let history = self.inner.journaled_history(thread_id).await?;
        let mut wanted: Vec<u32> = wanted.to_vec();
        wanted.sort_unstable();
        wanted.dedup();
        wanted.truncate(MAX_ENTRIES);
        let found: Vec<(u32, &HistoryMessage)> = wanted
            .iter()
            .filter_map(|&entry| {
                let index = usize::try_from(entry).ok()?.checked_sub(1)?;
                history.get(index).map(|message| (entry, message))
            })
            .collect();
        let missing: Vec<u32> = wanted
            .iter()
            .copied()
            .filter(|entry| !found.iter().any(|(have, _)| have == entry))
            .collect();
        // Tool entries are read back whole from the journal.
        let tools: HashSet<(&str, &str)> = found
            .iter()
            .filter(|(_, message)| message.message.role == MessageRole::System)
            .map(|(_, message)| (message.turn_id.as_str(), message.item_id.as_str()))
            .collect();
        let calls = if tools.is_empty() {
            HashMap::new()
        } else {
            self.recall_tool_calls(thread_id, &tools).await
        };
        let redactor = self.inner.redactor.get().map(Arc::as_ref);
        // Every entry's text is masked whole here (path 9): a message as the
        // person or the agent wrote it can hold what the index never would.
        let entries = found
            .into_iter()
            .map(|(entry, message)| {
                let (role, kind, text) = match message.message.role {
                    MessageRole::User => ("user", None, mask_all(&message.message.text, redactor)),
                    MessageRole::Assistant => {
                        ("assistant", None, mask_all(&message.message.text, redactor))
                    }
                    MessageRole::System => {
                        let call = calls.get(&(message.turn_id.clone(), message.item_id.clone()));
                        let text = call
                            .and_then(|call| thread_recall::tool_text(call, redactor))
                            .unwrap_or_else(|| mask_all(&message.message.text, redactor));
                        let kind = call.map_or(RecallKind::Tool, thread_recall::tool_kind);
                        ("activity", Some(kind.as_str()), text)
                    }
                };
                RecallEntry {
                    entry,
                    role,
                    kind,
                    text,
                }
            })
            .collect();
        Ok(RecallEntries {
            entries,
            missing,
            total: history.len(),
        })
    }

    /// The latest finished state of each tool call `wanted` names.
    async fn recall_tool_calls(
        &self,
        thread_id: &ThreadId,
        wanted: &HashSet<(&str, &str)>,
    ) -> HashMap<(TurnId, String), ToolCall> {
        let events = match self.inner.journal.read_wire_since(thread_id, 0).await {
            Ok(events) => events,
            Err(error) => {
                tracing::warn!(%error, "could not read tool calls for thread_read");
                return HashMap::new();
            }
        };
        let mut calls = HashMap::new();
        for wire in events {
            let (turn_id, tool_call) = match wire.event {
                Event::ToolCall {
                    turn_id, tool_call, ..
                }
                | Event::ItemCompleted {
                    turn_id,
                    item: Item::ToolCall { tool_call, .. },
                    ..
                } => (turn_id, tool_call),
                _ => continue,
            };
            if tool_call.status == ToolCallStatus::Running
                || !wanted.contains(&(turn_id.as_str(), tool_call.tool_call_id.as_str()))
            {
                continue;
            }
            calls.insert((turn_id, tool_call.tool_call_id.clone()), tool_call);
        }
        calls
    }

    /// The recall index, for tests and the daemon's own checks.
    pub fn thread_recall(&self) -> Option<Arc<ThreadRecall>> {
        self.inner.recall.get().cloned()
    }
}

/// Places index hits in the calling thread's history: each hit becomes the
/// entry with its turn and item id, hits the history does not hold are
/// dropped, one hit per entry is kept (the best), and those matching every
/// term rank first, then by score.
fn place(
    mut raw: Vec<RawHit>,
    positions: &HashMap<(&str, &str), u32>,
    limit: usize,
) -> Vec<(u32, RawHit)> {
    raw.sort_by(|a, b| {
        b.all_terms.cmp(&a.all_terms).then(
            a.score
                .partial_cmp(&b.score)
                .unwrap_or(std::cmp::Ordering::Equal),
        )
    });
    let mut seen: HashSet<u32> = HashSet::new();
    let mut placed = Vec::new();
    for hit in raw {
        let Some(&entry) = positions.get(&(hit.turn_id.as_str(), hit.item_id.as_str())) else {
            continue;
        };
        if !seen.insert(entry) {
            continue;
        }
        placed.push((entry, hit));
        if placed.len() == limit {
            break;
        }
    }
    placed
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::thread_recall::RecallRole;

    fn raw(thread: &str, turn: &str, item: &str, all_terms: bool, score: f64) -> RawHit {
        RawHit {
            thread_id: ThreadId::new(thread),
            turn_id: TurnId::new(turn),
            item_id: item.into(),
            seq: 1,
            role: RecallRole::User,
            kind: RecallKind::Message,
            all_terms,
            score,
        }
    }

    #[test]
    fn hits_outside_the_history_are_dropped_and_each_entry_is_kept_once() {
        let positions: HashMap<(&str, &str), u32> =
            [(("t1", "m1"), 1), (("t1", "c1"), 2), (("t2", "m2"), 3)]
                .into_iter()
                .collect();
        let hits = vec![
            // A fork parent's copy of the same entry, scored a little worse.
            raw("th_parent", "t1", "m1", true, -1.0),
            raw("th_child", "t1", "m1", true, -2.0),
            // Past a rewind, or after the fork point: not in the history.
            raw("th_child", "t9", "m9", true, -9.0),
            // Only some terms: ranks after every all-terms hit.
            raw("th_child", "t2", "m2", false, -8.0),
            raw("th_child", "t1", "c1", true, -0.5),
        ];
        let placed = place(hits, &positions, 10);
        let entries: Vec<u32> = placed.iter().map(|(entry, _)| *entry).collect();
        assert_eq!(entries, vec![1, 2, 3]);
        assert_eq!(
            placed[0].1.thread_id.as_str(),
            "th_child",
            "the best copy wins"
        );
        assert_eq!(
            place(
                placed.into_iter().map(|(_, hit)| hit).collect(),
                &positions,
                2
            )
            .len(),
            2
        );
    }
}
