//! Withdrawals: what a conversation was shown that is no longer true
//! (ADR-243, DESIGN §6.4).
//!
//! Every note a turn delivered is a row in `memory_injections`. For one
//! thread's current conversation (the rows since it last started fresh,
//! P1's `delivery = session` rows included), a note that has since been
//! deleted, archived, superseded, turned into a suggestion, dropped out of
//! core, or now trips a secret check is **withdrawn**; one at a newer
//! revision is **replaced** with its new text. The daemon sends those lines
//! in a `<rein_memory_update>` block on the thread's next plain prompt and
//! records each one as an `update` row, so a line goes once per
//! conversation: a later session of the same conversation still has it in
//! its history.
//!
//! This module also holds the other delivery queries the bundle needs: the
//! title index (a newest-first fallback until retrieval v2 ships its own),
//! who holds a note (for Start them fresh), and the person's "Not
//! relevant" feedback.

use std::collections::{HashMap, HashSet};

use chrono::{DateTime, Utc};
use rein_core::secrets::LiveSecrets;
use rein_protocol::{Memory, MemoryId, MemoryScopeKind, MemoryStatus, MemoryTier, ThreadId};
use sqlx::{QueryBuilder, Row, Sqlite};

use crate::store::{Access, COLUMNS, row_to_memory, store_error, ts};
use crate::{MemoryError, MemoryStore};

/// The reason stored on an `update` row whose line replaced a note.
pub const REPLACED: &str = "replaced";
/// The reason stored on an `update` row whose line withdrew a note.
pub const WITHDRAWN: &str = "withdrawn";

/// How a delivered note changed.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Change {
    /// It must no longer be relied on.
    Withdrawn,
    /// Its text changed; the line carries the new text.
    Replaced {
        /// The new title.
        title: String,
        /// The new body.
        body: String,
        /// The revision the new text is.
        revision: u32,
    },
}

/// One line of a `<rein_memory_update>`.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Withdrawal {
    /// The note.
    pub memory_id: MemoryId,
    /// Its handle, as the conversation saw it.
    pub handle: String,
    /// The revision the conversation was last shown.
    pub shown_revision: u32,
    /// What changed.
    pub change: Change,
}

impl Withdrawal {
    /// The line, before the update block flattens and escapes it:
    /// `m7k2q9 withdrawn` or `m3fq2a replaced: <title> — <body>`.
    pub fn line(&self) -> String {
        match &self.change {
            Change::Withdrawn => format!("{} withdrawn", self.handle),
            Change::Replaced { title, body, .. } => {
                let body = body.trim();
                if body.is_empty() {
                    format!("{} replaced: {}", self.handle, title.trim())
                } else {
                    format!("{} replaced: {} — {}", self.handle, title.trim(), body)
                }
            }
        }
    }

    /// The revision an `update` row for this line records: the new one for
    /// a replacement, and 0 (never a real revision) for a withdrawal, so a
    /// session's dedupe set tells the line apart from the note it withdraws.
    pub fn recorded_revision(&self) -> u32 {
        match &self.change {
            Change::Withdrawn => 0,
            Change::Replaced { revision, .. } => *revision,
        }
    }

    /// The reason an `update` row for this line records.
    pub fn reason(&self) -> &'static str {
        match self.change {
            Change::Withdrawn => WITHDRAWN,
            Change::Replaced { .. } => REPLACED,
        }
    }
}

/// What the conversation last saw of one note.
#[derive(Clone, Debug)]
struct Shown {
    revision: u32,
    tier: MemoryTier,
    /// A withdrawal line already went for it.
    settled: bool,
}

/// Whether a note is core memory now (the rule `core_candidates` reads).
fn core_eligible(memory: &Memory, now: DateTime<Utc>) -> bool {
    memory.status == MemoryStatus::Active
        && memory.valid_to.is_none()
        && memory.expires_at.is_none_or(|at| at > now)
        && (memory.pinned
            || ((memory.origin.is_from_person() || memory.accepted)
                && matches!(
                    memory.scope.kind,
                    MemoryScopeKind::Global | MemoryScopeKind::Project
                )))
}

/// The withdrawal lines one thread's conversation is owed.
///
/// `since` is when the conversation started (`None` for a thread from
/// before ADR-243: every row of the thread counts). Rows of a note whose
/// latest row is already a withdrawal are settled. A note a later row
/// delivered again (core, index, relevant, or a replacement line) is judged
/// against that latest revision.
pub async fn pending(
    store: &MemoryStore,
    thread_id: &ThreadId,
    since: Option<DateTime<Utc>>,
    live: &dyn LiveSecrets,
) -> Result<Vec<Withdrawal>, MemoryError> {
    let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(
        "SELECT memory_id, revision, tier FROM memory_injections WHERE thread_id = ",
    );
    builder.push_bind(thread_id.as_str().to_owned());
    if let Some(since) = since {
        builder.push(" AND at >= ");
        builder.push_bind(ts(since));
    }
    builder.push(" ORDER BY id");
    let rows = builder
        .build()
        .fetch_all(store.pool())
        .await
        .map_err(store_error)?;
    // Latest row per note, in the order the notes were last shown.
    let mut order: Vec<MemoryId> = Vec::new();
    let mut shown: HashMap<MemoryId, Shown> = HashMap::new();
    for row in rows {
        let id = MemoryId::new(row.get::<String, _>("memory_id"));
        let tier = MemoryTier::parse(&row.get::<String, _>("tier")).unwrap_or(MemoryTier::Relevant);
        let revision = u32::try_from(row.get::<i64, _>("revision")).unwrap_or(0);
        // A withdrawal line is recorded at revision 0, which no note has
        // (a delete clears every row's reasons, so they cannot tell).
        let settled = tier == MemoryTier::Update && revision == 0;
        order.retain(|seen| *seen != id);
        order.push(id.clone());
        shown.insert(
            id,
            Shown {
                revision,
                tier,
                settled,
            },
        );
    }
    order.retain(|id| shown.get(id).is_some_and(|shown| !shown.settled));
    if order.is_empty() {
        return Ok(Vec::new());
    }
    let current = load(store, &order).await?;
    let now = Utc::now();
    let mut out = Vec::new();
    for id in order {
        let Some(seen) = shown.get(&id) else {
            continue;
        };
        let change = match current.get(&id) {
            None => Some(Change::Withdrawn),
            Some(memory) => judge(memory, seen, now, live),
        };
        if let Some(change) = change {
            out.push(Withdrawal {
                handle: crate::handles::handle(&id),
                memory_id: id,
                shown_revision: seen.revision,
                change,
            });
        }
    }
    Ok(out)
}

fn judge(
    memory: &Memory,
    seen: &Shown,
    now: DateTime<Utc>,
    live: &dyn LiveSecrets,
) -> Option<Change> {
    let gone = memory.status != MemoryStatus::Active
        || memory.valid_to.is_some()
        || memory.expires_at.is_some_and(|at| at <= now);
    // Unpinned (or otherwise no longer core) after it went out as core.
    let left_core = seen.tier == MemoryTier::Core && !core_eligible(memory, now);
    // A note that now holds a secret is never repeated, not even to retract
    // its words.
    let secret = rein_core::secrets::check(&memory.title, live).is_some()
        || rein_core::secrets::check(&memory.body, live).is_some();
    if gone || left_core || secret {
        return Some(Change::Withdrawn);
    }
    (memory.revision > seen.revision).then(|| Change::Replaced {
        title: memory.title.clone(),
        body: memory.body.clone(),
        revision: memory.revision,
    })
}

/// The notes with these ids, whatever their status.
async fn load(
    store: &MemoryStore,
    ids: &[MemoryId],
) -> Result<HashMap<MemoryId, Memory>, MemoryError> {
    let mut out = HashMap::new();
    for chunk in ids.chunks(200) {
        let mut builder: QueryBuilder<'_, Sqlite> =
            QueryBuilder::new(format!("SELECT {COLUMNS} FROM memories m WHERE m.id IN ("));
        let mut separated = builder.separated(", ");
        for id in chunk {
            separated.push_bind(id.as_str().to_owned());
        }
        separated.push_unseparated(")");
        let rows = builder
            .build()
            .fetch_all(store.pool())
            .await
            .map_err(store_error)?;
        for row in &rows {
            let (memory, _) = row_to_memory(row)?;
            out.insert(memory.id.clone(), memory);
        }
    }
    Ok(out)
}

/// The title index (DESIGN DL-24): active project notes not in `exclude`
/// (the core tier), newest use or change first, at most `limit`. Not the
/// older side of an open conflict pair. A newest-first fallback until the
/// retrieval v2 query replaces it behind this signature.
pub async fn title_index(
    store: &MemoryStore,
    access: &Access,
    exclude: &HashSet<MemoryId>,
    limit: u32,
) -> Result<Vec<Memory>, MemoryError> {
    let Access::Scoped(set) = access else {
        return Ok(Vec::new());
    };
    let Some(project) = set.project.clone() else {
        return Ok(Vec::new());
    };
    let mut builder: QueryBuilder<'_, Sqlite> = QueryBuilder::new(format!(
        "SELECT {COLUMNS} FROM memories m WHERE m.status = 'active' AND m.valid_to IS NULL \
         AND m.scope_kind = 'project' AND m.scope_id = "
    ));
    builder.push_bind(project);
    builder.push(" AND (m.expires_at IS NULL OR m.expires_at > ");
    builder.push_bind(ts(Utc::now()));
    builder.push(
        ") AND NOT (m.conflicts_with IS NOT NULL AND EXISTS (SELECT 1 FROM memories o \
         WHERE o.id = m.conflicts_with AND o.status = 'active' AND o.updated_at > m.updated_at))",
    );
    builder
        .push(" ORDER BY MAX(COALESCE(m.last_used_at, ''), m.updated_at) DESC, m.id DESC LIMIT ");
    // Room for the excluded core notes, which are filtered below.
    let wanted = limit.saturating_add(u32::try_from(exclude.len()).unwrap_or(u32::MAX));
    builder.push_bind(i64::from(wanted.clamp(1, 400)));
    let rows = builder
        .build()
        .fetch_all(store.pool())
        .await
        .map_err(store_error)?;
    let mut out = Vec::new();
    for row in &rows {
        let (memory, _) = row_to_memory(row)?;
        if exclude.contains(&memory.id) {
            continue;
        }
        out.push(memory);
        if out.len() >= limit as usize {
            break;
        }
    }
    Ok(out)
}

/// The threads that were shown a note, with when each last was. Rows of
/// withdrawal lines count too: the note's old text is still in that
/// conversation's history.
pub async fn deliveries(
    store: &MemoryStore,
    memory_id: &MemoryId,
) -> Result<Vec<(ThreadId, DateTime<Utc>)>, MemoryError> {
    let rows = sqlx::query(
        "SELECT thread_id, MAX(at) AS at FROM memory_injections WHERE memory_id = ? \
         GROUP BY thread_id ORDER BY at DESC",
    )
    .bind(memory_id.as_str())
    .fetch_all(store.pool())
    .await
    .map_err(store_error)?;
    Ok(rows
        .iter()
        .filter_map(|row| {
            let at: String = row.get("at");
            let at = DateTime::parse_from_rfc3339(&at).ok()?.with_timezone(&Utc);
            Some((ThreadId::new(row.get::<String, _>("thread_id")), at))
        })
        .collect())
}

/// The person said a note a thread was shown did not fit: counted on the
/// note, locally. Bookkeeping only: it never changes what a block holds.
pub async fn not_relevant(store: &MemoryStore, memory_id: &MemoryId) -> Result<bool, MemoryError> {
    let mut tx = store.begin_write().await?;
    let done =
        sqlx::query("UPDATE memories SET not_useful_count = not_useful_count + 1 WHERE id = ?")
            .bind(memory_id.as_str())
            .execute(&mut **tx)
            .await
            .map_err(store_error)?
            .rows_affected()
            > 0;
    tx.commit_bookkeeping().await?;
    Ok(done)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::store::{Change as Edit, InjectionRecord, NewMemory};
    use crate::{Actor, ScopeSet};
    use rein_core::secrets::NoLiveSecrets;
    use rein_protocol::{MemoryDelivery, MemoryKind, MemoryOrigin};

    async fn store() -> (tempfile::TempDir, MemoryStore) {
        let dir = tempfile::tempdir().unwrap();
        let store = MemoryStore::open(dir.path().join("memory.db"))
            .await
            .unwrap();
        (dir, store)
    }

    fn record(memory: &Memory, tier: MemoryTier, delivery: MemoryDelivery) -> InjectionRecord {
        InjectionRecord {
            thread_id: ThreadId::new("t1"),
            session_key: "t1:boot:1:0".into(),
            memory_id: memory.id.clone(),
            revision: memory.revision,
            tier,
            delivery,
            tokens: 10,
            reasons: Vec::new(),
            turn_id: None,
            at: Utc::now(),
        }
    }

    fn new(scope_kind: MemoryScopeKind, scope_id: &str, title: &str) -> NewMemory {
        NewMemory {
            kind: Some(MemoryKind::Fact),
            scope_kind,
            scope_id: scope_id.into(),
            title: title.into(),
            body: format!("{title} body"),
            details: None,
            tags: Vec::new(),
            origin: MemoryOrigin::UserAuthored,
            status: MemoryStatus::Active,
            pinned: false,
            accepted: true,
            local_only: false,
            external_ctx: false,
            origin_model: None,
            proposal: None,
            source_harness: None,
            source_thread_id: None,
            source_turn_id: None,
            expires_at: None,
        }
    }

    async fn note(store: &MemoryStore, title: &str) -> Memory {
        store
            .insert(
                new(MemoryScopeKind::Global, "global", title),
                &Actor::User,
                "written in rein",
            )
            .await
            .unwrap()
    }

    async fn owed(store: &MemoryStore, since: Option<DateTime<Utc>>) -> Vec<Withdrawal> {
        pending(store, &ThreadId::new("t1"), since, &NoLiveSecrets)
            .await
            .unwrap()
    }

    #[tokio::test]
    async fn a_note_p1_put_in_a_claude_snapshot_is_withdrawn_after_a_delete() {
        let (_dir, store) = store().await;
        let kept = note(&store, "Keep me").await;
        let gone = note(&store, "Delete me").await;
        // P1 delivered both through the append file, before the upgrade.
        store
            .record_injections(&[
                record(&kept, MemoryTier::Core, MemoryDelivery::Session),
                record(&gone, MemoryTier::Core, MemoryDelivery::Session),
            ])
            .await
            .unwrap();
        store.delete(&gone.id, &Actor::User).await.unwrap();
        let lines = owed(&store, None).await;
        assert_eq!(lines.len(), 1, "{lines:?}");
        assert_eq!(lines[0].change, Change::Withdrawn);
        assert_eq!(
            lines[0].line(),
            format!("{} withdrawn", crate::handles::handle(&gone.id))
        );
        // Once its line is recorded, it is settled (the row of a deleted
        // note loses its reasons, which still reads as a withdrawal).
        store
            .record_injections(&[InjectionRecord {
                revision: 0,
                reasons: vec![WITHDRAWN.into()],
                ..record(&gone, MemoryTier::Update, MemoryDelivery::Prompt)
            }])
            .await
            .unwrap();
        assert!(owed(&store, None).await.is_empty());
    }

    #[tokio::test]
    async fn an_edited_note_is_replaced_once_and_an_unpinned_agent_note_leaves_core() {
        let (_dir, store) = store().await;
        let edited = note(&store, "Use pnpm").await;
        let mut agent = new(MemoryScopeKind::Global, "global", "Pinned agent note");
        agent.origin = MemoryOrigin::AgentProposed;
        agent.accepted = false;
        agent.pinned = true;
        let pinned = store.insert(agent, &Actor::User, "pinned").await.unwrap();
        store
            .record_injections(&[
                record(&edited, MemoryTier::Core, MemoryDelivery::Prompt),
                record(&pinned, MemoryTier::Core, MemoryDelivery::Prompt),
            ])
            .await
            .unwrap();
        let now = store
            .update(
                &edited.id,
                Edit {
                    body: Some("Use pnpm 9".into()),
                    ..Edit::default()
                },
                &Actor::User,
                "edited in rein",
                None,
            )
            .await
            .unwrap();
        store
            .update(
                &pinned.id,
                Edit {
                    pinned: Some(false),
                    ..Edit::default()
                },
                &Actor::User,
                "unpinned",
                None,
            )
            .await
            .unwrap();
        let lines = owed(&store, None).await;
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(
            lines[0].line().ends_with("replaced: Use pnpm — Use pnpm 9"),
            "{}",
            lines[0].line()
        );
        assert_eq!(lines[0].recorded_revision(), now.revision);
        assert_eq!(lines[1].change, Change::Withdrawn, "unpinned out of core");
        store
            .record_injections(&[
                InjectionRecord {
                    revision: now.revision,
                    reasons: vec![REPLACED.into()],
                    ..record(&edited, MemoryTier::Update, MemoryDelivery::Prompt)
                },
                InjectionRecord {
                    revision: lines[1].recorded_revision(),
                    reasons: vec![WITHDRAWN.into()],
                    ..record(&pinned, MemoryTier::Update, MemoryDelivery::Prompt)
                },
            ])
            .await
            .unwrap();
        assert!(owed(&store, None).await.is_empty(), "each line goes once");
        // Rows from before the conversation started do not count.
        let later = Utc::now() + chrono::TimeDelta::seconds(5);
        store.delete(&edited.id, &Actor::User).await.unwrap();
        assert!(owed(&store, Some(later)).await.is_empty());
        // A replaced, then deleted note is still withdrawn.
        let gone = owed(&store, None).await;
        assert_eq!(gone.len(), 1);
        assert_eq!(gone[0].change, Change::Withdrawn);
    }

    #[tokio::test]
    async fn the_title_index_lists_project_notes_newest_first_without_core() {
        let (_dir, store) = store().await;
        let mut ids = Vec::new();
        for title in ["one", "two", "three"] {
            let memory = store
                .insert(
                    new(MemoryScopeKind::Project, "git:abc", title),
                    &Actor::User,
                    "written in rein",
                )
                .await
                .unwrap();
            ids.push(memory.id);
            tokio::time::sleep(std::time::Duration::from_millis(5)).await;
        }
        let access = Access::Scoped(ScopeSet {
            global: true,
            project: Some("git:abc".into()),
            threads: Vec::new(),
        });
        let exclude: HashSet<MemoryId> = [ids[2].clone()].into_iter().collect();
        let index = title_index(&store, &access, &exclude, 20).await.unwrap();
        let titles: Vec<&str> = index.iter().map(|memory| memory.title.as_str()).collect();
        assert_eq!(titles, ["two", "one"]);
        assert!(
            title_index(&store, &Access::Everything, &exclude, 20)
                .await
                .unwrap()
                .is_empty()
        );
        // Who holds a note, and the person's feedback.
        let one = store
            .get(&ids[0], &Access::Everything)
            .await
            .unwrap()
            .unwrap();
        store
            .record_injections(&[record(&one, MemoryTier::Index, MemoryDelivery::Prompt)])
            .await
            .unwrap();
        let held = deliveries(&store, &ids[0]).await.unwrap();
        assert_eq!(held.len(), 1);
        assert_eq!(held[0].0, ThreadId::new("t1"));
        assert!(not_relevant(&store, &ids[0]).await.unwrap());
        let after = store
            .get(&ids[0], &Access::Everything)
            .await
            .unwrap()
            .unwrap();
        assert_eq!(after.not_useful_count, 1);
    }
}
